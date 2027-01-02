mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use common::{fresh_dir as fresh_temp_dir, workspace_root};
use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
};

struct CachedSelfhostStages {
    _dir: PathBuf,
    stage1: PathBuf,
    stage2: PathBuf,
}

static CACHED_SELFHOST_STAGES: OnceLock<CachedSelfhostStages> = OnceLock::new();

fn cached_stages() -> &'static CachedSelfhostStages {
    CACHED_SELFHOST_STAGES.get_or_init(|| {
        let root = workspace_root();
        std::env::set_var("ICHOR_STD_PATH", root.join("std"));
        let dir = fresh_temp_dir("cached_stages");
        let compiler_entry = root.join("compiler/main.ichor");
        let stage1 = dir.join("ichorc_stage1");
        let stage2 = dir.join("ichorc_stage2");
        compile_with_stage0(&compiler_entry, &stage1);
        let s1_build = Command::new(&stage1)
            .current_dir(&root)
            .args(["build", "compiler/main.ichor", "--opt=1", "-o"])
            .arg(&stage2)
            .output_retry()
            .expect("stage1 build stage2");
        assert!(
            s1_build.status.success(),
            "Stage 1 failed to build Stage 2: {}",
            String::from_utf8_lossy(&s1_build.stderr)
        );
        CachedSelfhostStages {
            _dir: dir,
            stage1,
            stage2,
        }
    })
}

fn cached_stage1() -> &'static Path {
    cached_stages().stage1.as_path()
}

fn cached_stage2() -> &'static Path {
    cached_stages().stage2.as_path()
}

fn compile_with_stage0(src: &Path, out: &Path) {
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(out.to_path_buf()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    if let Err(diags) = compile_file(src, &opts) {
        let content = fs::read_to_string(src).unwrap_or_default();
        panic!(
            "Stage 0 failed to compile `{}`:\n{}",
            src.display(),
            render_diagnostics(&src.display().to_string(), &content, &diags)
        );
    }
}

#[test]
fn test_ffi_and_platform_interop_stdlib() {
    let root = workspace_root();
    let dir = fresh_temp_dir("ffi_interop");
    let src_path = dir.join("ffi_interop_test.ichor");
    let bin_path = dir.join("ffi_interop_bin");
    let probe_file = dir.join("probe.txt");

    let src = format!(
        r#"
import std::sys::ffi;
import std::mem;
import std::io::stdio;
import std::fs::file;
import std::env;
import std::process;

// SAFETY: Standard C library `labs(long)` matches `(i64) -> i64` on LP64 targets.
extern "C" fn labs(x: i64) -> i64;

fn main() -> i64 {{
    // 1. Direct extern "C" call
    // SAFETY: `labs(-12345)` is pure and cannot overflow.
    if unsafe {{ labs(-12345) }} != 12345 {{
        return 1;
    }}

    // 2. CLI arguments
    let argc = env_args_count();
    if argc < 2 {{
        return 2;
    }}
    let arg1_len = env_arg_len(1);
    let arg1_buf = mem_rt_alloc(arg1_len + 1);
    env_arg_copy(1, arg1_buf, arg1_len);
    let arg_ok = bytes_eq_cstr(arg1_buf, arg1_len, "ichor-arg-ok");
    // SAFETY: `arg1_buf` was allocated above by `mem_rt_alloc` and is freed once.
    unsafe {{ mem_rt_free(arg1_buf); }}
    if !arg_ok {{
        return 3;
    }}

    // 3. Environment variable
    let env_len = env_get_cstr_len("ICHOR_INTEROP_TEST_VAR");
    if env_len <= 0 {{
        return 4;
    }}
    let env_buf = mem_rt_alloc(env_len + 1);
    env_get_cstr_copy("ICHOR_INTEROP_TEST_VAR", env_buf, env_len);
    let env_ok = bytes_eq_cstr(env_buf, env_len, "platform-bridge-42");
    // SAFETY: `env_buf` was allocated above by `mem_rt_alloc` and is freed once.
    unsafe {{ mem_rt_free(env_buf); }}
    if !env_ok {{
        return 5;
    }}

    // 4. Filesystem write/read/exists/remove
    let p = "{probe}";
    let data = "self-hosting-ready";
    if fs_write_file_cstr(p, cstr_ptr_u64(data), cstr_len(data)) != 0 {{
        return 6;
    }}
    if !fs_exists_cstr(p) {{
        return 7;
    }}
    let fb = fs_read_file_cstr(p);
    if fb.err != 0 {{
        return 8;
    }}
    let fs_ok = bytes_eq_cstr(fb.ptr, fb.len, data);
    fs_free_file_bytes(fb);
    fs_remove_cstr(p);
    if !fs_ok {{
        return 9;
    }}

    // 5. Process PID and exec
    if process_pid() <= 0 {{
        return 10;
    }}
    if process_exec_cstr("true") != 0 {{
        return 11;
    }}

    stdout_writeln_cstr("interop-pass");
    return 0;
}}
"#,
        probe = probe_file.display()
    );
    fs::write(&src_path, src).expect("write test .ichor");

    // Ensure Stage 0 can resolve `std::*` via ICHOR_STD_PATH
    std::env::set_var("ICHOR_STD_PATH", root.join("std"));
    compile_with_stage0(&src_path, &bin_path);

    let out = Command::new(&bin_path)
        .arg("ichor-arg-ok")
        .env("ICHOR_INTEROP_TEST_VAR", "platform-bridge-42")
        .output_retry()
        .expect("run ffi_interop_bin");

    let _ = fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "ffi_interop_bin exited with {:?}, stdout={}, stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "interop-pass");
}

#[test]
fn test_stage0_to_stage1_to_stage2_fixed_point_bootstrap() {
    let root = workspace_root();
    let dir = fresh_temp_dir("bootstrap");
    let compiler_entry = root.join("compiler/main.ichor");
    let stage1 = dir.join("ichorc_stage1");
    let stage2 = dir.join("ichorc_stage2");
    let stage1_c = dir.join("stage1_self.c");
    let stage2_c = dir.join("stage2_self.c");

    // Stage 0 (Rust) -> Stage 1 (.ichor compiler binary)
    compile_with_stage0(&compiler_entry, &stage1);

    let v1 = Command::new(&stage1)
        .arg("version")
        .output_retry()
        .expect("run stage1 version");
    assert!(v1.status.success());
    assert!(String::from_utf8_lossy(&v1.stdout).contains("ichorc"));

    // Stage 1 -> Stage 2 (self-compilation)
    let s1_build = Command::new(&stage1)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--opt=1", "-o"])
        .arg(&stage2)
        .output_retry()
        .expect("stage1 build stage2");
    assert!(
        s1_build.status.success(),
        "Stage 1 failed to compile Stage 2:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&s1_build.stdout),
        String::from_utf8_lossy(&s1_build.stderr)
    );

    // Fixed-point check: Stage 1 emitted C == Stage 2 emitted C (bit-for-bit identical)
    let s1_emit = Command::new(&stage1)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--emit=c", "-o"])
        .arg(&stage1_c)
        .output_retry()
        .expect("stage1 emit-c");
    assert!(s1_emit.status.success());

    let s2_emit = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--emit=c", "-o"])
        .arg(&stage2_c)
        .output_retry()
        .expect("stage2 emit-c");
    assert!(s2_emit.status.success());

    let c1 = fs::read(&stage1_c).expect("read stage1_self.c");
    let c2 = fs::read(&stage2_c).expect("read stage2_self.c");
    assert!(!c1.is_empty(), "Stage 1 emitted empty C");
    assert_eq!(
        c1, c2,
        "Stage 1 and Stage 2 emitted C must be bit-for-bit identical (fixed-point)"
    );

    // Compile & execute sample `.ichor` programs with Stage 2
    for (example, expected) in [
        ("examples/hello.ichor", "55"),
        ("examples/ownership.ichor", "350"),
        ("compiler/examples/ffi_platform.ichor", "ichor-ffi-platform-ok"),
    ] {
        let bin = dir.join(format!(
            "s2_{}",
            Path::new(example).file_stem().unwrap().to_str().unwrap()
        ));
        let b = Command::new(&stage2)
            .current_dir(&root)
            .args(["build", example, "--opt=1", "-o"])
            .arg(&bin)
            .output_retry()
            .expect("stage2 build example");
        assert!(
            b.status.success(),
            "Stage 2 failed to compile {}:\n{}",
            example,
            String::from_utf8_lossy(&b.stderr)
        );
        let r = Command::new(&bin)
            .output_retry()
            .expect("run stage2 example");
        assert!(r.status.success(), "Stage 2 example {} failed", example);
        assert_eq!(
            String::from_utf8_lossy(&r.stdout).trim(),
            expected,
            "Stage 2 example {} output mismatch",
            example
        );
    }

    // Verify Stage 2 enforces mandatory `.ichor` extension
    let bad_ext = dir.join("invalid.rs");
    fs::write(&bad_ext, "fn main() {}\n").expect("write invalid.rs");
    let bad_res = Command::new(&stage2)
        .args(["check"])
        .arg(&bad_ext)
        .output_retry()
        .expect("run stage2 check on .rs");
    assert!(
        !bad_res.status.success(),
        "Stage 2 must reject non-.ichor source files"
    );
    assert!(
        String::from_utf8_lossy(&bad_res.stderr).contains(".ichor"),
        "expected .ichor extension diagnostic, got: {}",
        String::from_utf8_lossy(&bad_res.stderr)
    );

    // Verify Stage 2 enforces `unsafe` boundary for `extern "C"` calls (E0403)
    let bad_ffi = dir.join("bad_ffi.ichor");
    fs::write(
        &bad_ffi,
        "extern \"C\" fn labs(x: i64) -> i64;\nfn main() { labs(-1); }\n",
    )
    .expect("write bad_ffi.ichor");
    let bad_ffi_res = Command::new(&stage2)
        .args(["check"])
        .arg(&bad_ffi)
        .output_retry()
        .expect("run stage2 check on bad_ffi.ichor");
    assert!(
        !bad_ffi_res.status.success(),
        "Stage 2 must reject extern call outside unsafe"
    );
    assert!(
        String::from_utf8_lossy(&bad_ffi_res.stderr).contains("E0403"),
        "expected E0403 diagnostic, got: {}",
        String::from_utf8_lossy(&bad_ffi_res.stderr)
    );

    let _ = fs::remove_dir_all(&dir);
}

fn build_stage2_in(_dir: &Path) -> PathBuf {
    cached_stage2().to_path_buf()
}

#[test]
fn test_stage2_direct_native_elf64_and_wasm_emission() {
    let root = workspace_root();
    let dir = fresh_temp_dir("native_wasm");
    let stage2 = build_stage2_in(&dir);

    // 1. Direct native x86_64 ELF64 emission on Linux x86_64
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let hello_elf = dir.join("hello_native");
        let b = Command::new(&stage2)
            .current_dir(&root)
            .args(["build", "examples/hello.ichor", "--backend=native", "-o"])
            .arg(&hello_elf)
            .output_retry()
            .expect("stage2 build --backend=native");
        assert!(
            b.status.success(),
            "Stage 2 native ELF64 build failed: {}",
            String::from_utf8_lossy(&b.stderr)
        );
        let bytes = fs::read(&hello_elf).expect("read hello_native");
        assert!(bytes.len() > 120 && &bytes[0..4] == b"\x7fELF", "expected valid ELF64 header");
        let run = Command::new(&hello_elf)
            .output_retry()
            .expect("run hello_native");
        assert!(run.status.success(), "hello_native exited with {:?}", run.status.code());
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "55");

        // Custom program with loops, break/continue, and return code via --emit=elf
        let loop_src = dir.join("loop_native.ichor");
        let loop_elf = dir.join("loop_native");
        fs::write(
            &loop_src,
            r#"
fn sum_even(limit: i64) -> i64 {
    let mut i = 0;
    let mut acc = 0;
    while i < 100 {
        i += 1;
        if i > limit {
            break;
        }
        if (i % 2) != 0 {
            continue;
        }
        acc += i;
    }
    return acc;
}
fn main() -> i64 {
    println_i64(sum_even(10));
    return 0;
}
"#,
        )
        .expect("write loop_native.ichor");
        let b2 = Command::new(&stage2)
            .args(["build"])
            .arg(&loop_src)
            .args(["--emit=elf", "-o"])
            .arg(&loop_elf)
            .output_retry()
            .expect("stage2 build --emit=elf");
        assert!(b2.status.success(), "loop_native build failed: {}", String::from_utf8_lossy(&b2.stderr));
        let r2 = Command::new(&loop_elf)
            .output_retry()
            .expect("run loop_native");
        assert!(r2.status.success());
        assert_eq!(String::from_utf8_lossy(&r2.stdout).trim(), "30");
    }

    // 2. Direct WebAssembly 1.0 (.wasm) emission
    let wasm_src = dir.join("wasm_math.ichor");
    let wasm_out = dir.join("wasm_math.wasm");
    fs::write(
        &wasm_src,
        r#"
fn fib(n: i64) -> i64 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
fn sum_to(n: i64) -> i64 {
    let mut i = 1;
    let mut acc = 0;
    while i <= n {
        acc += i;
        i += 1;
    }
    return acc;
}
"#,
    )
    .expect("write wasm_math.ichor");
    let wb = Command::new(&stage2)
        .args(["build"])
        .arg(&wasm_src)
        .args(["--emit=wasm", "-o"])
        .arg(&wasm_out)
        .output_retry()
        .expect("stage2 build --emit=wasm");
    assert!(
        wb.status.success(),
        "Stage 2 Wasm build failed: {}",
        String::from_utf8_lossy(&wb.stderr)
    );
    let wbytes = fs::read(&wasm_out).expect("read wasm_math.wasm");
    assert!(
        wbytes.len() > 8 && &wbytes[0..8] == b"\x00asm\x01\x00\x00\x00",
        "expected valid WebAssembly 1.0 magic & version"
    );

    // If node is installed, validate and execute exported Wasm functions end-to-end
    if let Ok(node_check) = Command::new("node").arg("--version").output() {
        if node_check.status.success() {
            let script = format!(
                "const fs=require('fs');const b=fs.readFileSync({});if(!WebAssembly.validate(b))process.exit(2);WebAssembly.instantiate(b).then(m=>{{const e=m.instance.exports;console.log(e.fib(10n).toString()+','+e.sum_to(10n).toString());}});",
                serde_json_escape(&wasm_out.display().to_string())
            );
            let nrun = Command::new("node").args(["-e", &script]).output().expect("run node wasm");
            assert!(
                nrun.status.success(),
                "node Wasm execution failed: {}",
                String::from_utf8_lossy(&nrun.stderr)
            );
            assert_eq!(String::from_utf8_lossy(&nrun.stdout).trim(), "55,55");
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

fn serde_json_escape(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[test]
fn test_stage2_selfhosted_borrowck_diagnostics() {
    let dir = fresh_temp_dir("borrowck");
    let stage2 = build_stage2_in(&dir);

    let cases = [
        (
            "move_after_use.ichor",
            "struct Own { x: i64 }\nfn consume(o: Own) {}\nfn main() { let a = Own { x: 1 }; consume(a); consume(a); }\n",
            "E0301",
        ),
        (
            "assign_immut.ichor",
            "fn main() { let x = 1; x = 2; }\n",
            "E0302",
        ),
        (
            "mut_borrow_immut.ichor",
            "fn touch(p: &mut i64) { *p = 2; }\nfn main() { let x = 1; touch(&mut x); }\n",
            "E0303",
        ),
        (
            "assign_while_borrowed.ichor",
            "fn main() { let mut x = 1; let r = &x; x = 2; }\n",
            "E0304",
        ),
        (
            "double_mut_borrow.ichor",
            "fn pair(a: &mut i64, b: &mut i64) {}\nfn main() { let mut x = 1; pair(&mut x, &mut x); }\n",
            "E0305",
        ),
        (
            "imm_while_mut_borrowed.ichor",
            "fn main() { let mut x = 1; let r1 = &mut x; let r2 = &x; }\n",
            "E0306",
        ),
    ];

    for (name, src, expected_code) in cases {
        let p = dir.join(name);
        fs::write(&p, src).expect("write borrowck negative case");
        let out = Command::new(&stage2)
            .args(["check"])
            .arg(&p)
            .output_retry()
            .expect("run stage2 check");
        assert!(
            !out.status.success(),
            "Stage 2 borrowck should reject {} ({})",
            name,
            expected_code
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected_code),
            "expected {} for {}, got:\n{}",
            expected_code,
            name,
            stderr
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_incremental_cache_and_affected_tests() {
    let dir = fresh_temp_dir("incremental");
    let stage2 = build_stage2_in(&dir);
    let cache_dir = dir.join("cache");

    let lib_a = dir.join("lib_a.ichor");
    let lib_b = dir.join("lib_b.ichor");
    let test_a = dir.join("test_a.ichor");
    let test_b = dir.join("test_b.ichor");

    fs::write(&lib_a, "fn val_a() -> i64 { return 10; }\n").expect("write lib_a");
    fs::write(&lib_b, "fn val_b() -> i64 { return 20; }\n").expect("write lib_b");
    fs::write(&test_a, "import lib_a;\nfn main() -> i64 { return val_a(); }\n").expect("write test_a");
    fs::write(&test_b, "import lib_b;\nfn main() -> i64 { return val_b(); }\n").expect("write test_b");

    let cache_arg = format!("--cache-dir={}", cache_dir.display());

    // 1. Incremental check: cold miss -> warm hit -> edit -> miss
    let c1 = Command::new(&stage2)
        .args(["check"])
        .arg(&test_a)
        .args(["--incremental", &cache_arg])
        .output_retry()
        .expect("check 1");
    assert!(c1.status.success(), "check 1 failed: {}", String::from_utf8_lossy(&c1.stderr));
    assert!(!String::from_utf8_lossy(&c1.stdout).contains("incremental cache hit"));

    let c2 = Command::new(&stage2)
        .args(["check"])
        .arg(&test_a)
        .args(["--incremental", &cache_arg])
        .output_retry()
        .expect("check 2");
    assert!(c2.status.success());
    assert!(
        String::from_utf8_lossy(&c2.stdout).contains("incremental cache hit (2 modules unchanged)"),
        "expected cache hit, got: {}",
        String::from_utf8_lossy(&c2.stdout)
    );

    // 2. Affected-test selection: cold (both AFFECTED) -> clean (both SKIPPED) -> edit lib_a (test_a AFFECTED, test_b SKIPPED)
    let a1 = Command::new(&stage2)
        .args(["affected-tests", &cache_arg])
        .arg(&test_a)
        .arg(&test_b)
        .output_retry()
        .expect("affected 1");
    assert!(a1.status.success());
    let a1_out = String::from_utf8_lossy(&a1.stdout);
    assert!(a1_out.contains("AFFECTED:") && !a1_out.contains("SKIPPED:"), "cold affected output: {}", a1_out);

    let a2 = Command::new(&stage2)
        .args(["affected-tests", &cache_arg])
        .arg(&test_a)
        .arg(&test_b)
        .output_retry()
        .expect("affected 2");
    assert!(a2.status.success());
    let a2_out = String::from_utf8_lossy(&a2.stdout);
    assert!(a2_out.contains("SKIPPED:") && !a2_out.contains("AFFECTED:"), "clean affected output: {}", a2_out);

    // Edit lib_a.ichor -> only test_a should be affected!
    fs::write(&lib_a, "fn val_a() -> i64 { return 99; }\n").expect("update lib_a");
    let a3 = Command::new(&stage2)
        .args(["affected-tests", &cache_arg])
        .arg(&test_a)
        .arg(&test_b)
        .output_retry()
        .expect("affected 3");
    assert!(a3.status.success());
    let a3_out = String::from_utf8_lossy(&a3.stdout);
    assert!(
        a3_out.contains(&format!("AFFECTED: {}", test_a.display())),
        "expected test_a affected, got:\n{}",
        a3_out
    );
    assert!(
        a3_out.contains(&format!("SKIPPED: {}", test_b.display())),
        "expected test_b skipped, got:\n{}",
        a3_out
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_high_level_language_features() {
    let dir = fresh_temp_dir("high_level_lang");
    let stage2 = build_stage2_in(&dir);

    // 1. Positive end-to-end test: @derive, effect/needs/provide, race, verify
    let ok_src = dir.join("features_ok.ichor");
    let ok_bin = dir.join("features_ok_bin");
    fs::write(
        &ok_src,
        r#"
@derive(Copy, Clone, PartialEq, Default)
pub struct Point {
    x: i64,
    y: i64,
}

pub effect Audit {
    fn record(code: i64);
}

fn audited_sum(p: Point) -> i64 needs Audit {
    return p.x + p.y;
}

verify basic_math {
    assert(2 + 2 == 4);
    assume(true);
}

fn main() {
    let z = Point_default();
    let p = Point { x: 20, y: 22 };
    let c = Point_clone(&p);
    assert(Point_eq(&p, &c));
    assert(!Point_eq(&z, &p));

    let mut a = 1;
    let mut b = 2;
    race {
        { a += 10; },
        { b += 20; },
    }
    verify inline_check {
        assert(a == 11);
        assert(b == 22);
    }

    provide Audit = 1 {
        // Point has @derive(Copy), so it can be passed twice without E0301
        let r1 = audited_sum(p);
        let r2 = audited_sum(p);
        println_i64(r1 + r2);
    }
}
"#,
    )
    .expect("write features_ok.ichor");

    let build = Command::new(&stage2)
        .args(["build"])
        .arg(&ok_src)
        .args(["--opt=1", "-o"])
        .arg(&ok_bin)
        .output_retry()
        .expect("build features_ok");
    assert!(
        build.status.success(),
        "Stage 2 failed to build high-level features program:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&ok_bin)
        .output_retry()
        .expect("run features_ok_bin");
    assert!(run.status.success(), "features_ok_bin failed");
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "84");

    // 2. Negative test: unhandled `needs` effect (E0701)
    let bad_eff = dir.join("bad_effect.ichor");
    fs::write(
        &bad_eff,
        "effect Clock { fn now() -> i64; }\nfn tick() -> i64 needs Clock { return 1; }\nfn main() { tick(); }\n",
    )
    .expect("write bad_effect");
    let eff_res = Command::new(&stage2)
        .args(["check"])
        .arg(&bad_eff)
        .output_retry()
        .expect("check bad_effect");
    assert!(!eff_res.status.success());
    assert!(
        String::from_utf8_lossy(&eff_res.stderr).contains("E0701"),
        "expected E0701, got: {}",
        String::from_utf8_lossy(&eff_res.stderr)
    );

    // 3. Negative test: conflicting mutable borrow across `race` arms (E0305)
    let bad_race = dir.join("bad_race.ichor");
    fs::write(
        &bad_race,
        "fn main() { let mut x = 0; race { { x += 1; }, { x += 2; }, } }\n",
    )
    .expect("write bad_race");
    let race_res = Command::new(&stage2)
        .args(["check"])
        .arg(&bad_race)
        .output_retry()
        .expect("check bad_race");
    assert!(!race_res.status.success());
    assert!(
        String::from_utf8_lossy(&race_res.stderr).contains("E0305"),
        "expected E0305 for race data race, got: {}",
        String::from_utf8_lossy(&race_res.stderr)
    );

    // 4. Negative test: unknown `@derive` trait (E0209)
    let bad_derive = dir.join("bad_derive.ichor");
    fs::write(
        &bad_derive,
        "@derive(BogusTrait)\nstruct Foo { x: i64 }\nfn main() {}\n",
    )
    .expect("write bad_derive");
    let drv_res = Command::new(&stage2)
        .args(["check"])
        .arg(&bad_derive)
        .output_retry()
        .expect("check bad_derive");
    assert!(!drv_res.status.success());
    assert!(
        String::from_utf8_lossy(&drv_res.stderr).contains("E0209"),
        "expected E0209 for unknown derive, got: {}",
        String::from_utf8_lossy(&drv_res.stderr)
    );

    // 5. Positive test: `effect_op_call` parity (`impl Effect for Handler` + `Effect::op(args)`)
    let eff_op_src = dir.join("effect_op_call.ichor");
    let eff_op_c_bin = dir.join("effect_op_call_c");
    let eff_op_elf_bin = dir.join("effect_op_call_elf");
    let eff_op_wasm = dir.join("effect_op_call.wasm");
    fs::write(
        &eff_op_src,
        r#"
struct Calc {}
effect Math {
    fn add(a: i64, b: i64) -> i64;
}
impl Math for Calc {
    fn add(a: i64, b: i64) -> i64 {
        return a + b;
    }
}
fn compute(x: i64) -> i64 needs Math {
    return Math::add(x, 12);
}
fn main() -> i64 {
    let c = Calc {};
    let res = provide Math = c {
        compute(30)
    };
    println_i64(res);
    return 0;
}
"#,
    )
    .expect("write effect_op_call.ichor");

    let c_build = Command::new(&stage2)
        .args(["build"])
        .arg(&eff_op_src)
        .args(["-o"])
        .arg(&eff_op_c_bin)
        .output_retry()
        .expect("stage2 build effect_op_call C");
    assert!(
        c_build.status.success(),
        "Stage 2 C build failed:\n{}",
        String::from_utf8_lossy(&c_build.stderr)
    );
    let c_run = Command::new(&eff_op_c_bin)
        .output_retry()
        .expect("run effect_op_call C");
    assert!(c_run.status.success());
    assert_eq!(String::from_utf8_lossy(&c_run.stdout).trim(), "42");

    let elf_build = Command::new(&stage2)
        .args(["build", "--backend=native"])
        .arg(&eff_op_src)
        .args(["-o"])
        .arg(&eff_op_elf_bin)
        .output_retry()
        .expect("stage2 build effect_op_call ELF");
    assert!(
        elf_build.status.success(),
        "Stage 2 ELF64 build failed:\n{}",
        String::from_utf8_lossy(&elf_build.stderr)
    );
    let elf_run = Command::new(&eff_op_elf_bin)
        .output_retry()
        .expect("run effect_op_call ELF");
    assert!(elf_run.status.success());
    assert_eq!(String::from_utf8_lossy(&elf_run.stdout).trim(), "42");

    let wasm_build = Command::new(&stage2)
        .args(["build", "--emit=wasm"])
        .arg(&eff_op_src)
        .args(["-o"])
        .arg(&eff_op_wasm)
        .output_retry()
        .expect("stage2 build effect_op_call WASM");
    assert!(
        wasm_build.status.success(),
        "Stage 2 WASM build failed:\n{}",
        String::from_utf8_lossy(&wasm_build.stderr)
    );
    let wasm_bytes = fs::read(&eff_op_wasm).expect("read effect_op_call.wasm");
    assert!(wasm_bytes.starts_with(b"\0asm"), "invalid wasm header");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_selfhost_assert_failure_diagnostics_and_wasm_trap_contract() {
    let dir = fresh_temp_dir("selfhost_assert_contract");
    let stage1 = cached_stage1();
    let fail_src = dir.join("assert_fail.ichor");
    let fail_c_bin = dir.join("assert_fail_c");
    let fail_elf_bin = dir.join("assert_fail_elf");
    let fail_wasm = dir.join("assert_fail.wasm");

    fs::write(
        &fail_src,
        "fn main() -> i64 {\n    assert(1 == 2);\n    return 0;\n}\n",
    )
    .expect("write assert_fail.ichor");

    // 1. Self-hosted C backend: stderr diagnostic + exit(101) (not abort)
    let c_build = Command::new(stage1)
        .args(["build"])
        .arg(&fail_src)
        .args(["-o"])
        .arg(&fail_c_bin)
        .output_retry()
        .expect("stage1 build C assert_fail");
    assert!(
        c_build.status.success(),
        "Stage 1 C build failed:\n{}",
        String::from_utf8_lossy(&c_build.stderr)
    );
    let c_run = Command::new(&fail_c_bin)
        .output_retry()
        .expect("run assert_fail C");
    assert_eq!(
        c_run.status.code(),
        Some(101),
        "self-hosted C assert should exit 101, got {:?}",
        c_run.status
    );
    assert_eq!(
        String::from_utf8_lossy(&c_run.stderr),
        "assertion failed\n",
        "self-hosted C assert stderr mismatch"
    );

    // 2. Self-hosted ELF64 backend: stderr diagnostic + exit(101) (not silent exit 1)
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let elf_build = Command::new(stage1)
            .args(["build", "--backend=native"])
            .arg(&fail_src)
            .args(["-o"])
            .arg(&fail_elf_bin)
            .output_retry()
            .expect("stage1 build ELF assert_fail");
        assert!(
            elf_build.status.success(),
            "Stage 1 ELF build failed:\n{}",
            String::from_utf8_lossy(&elf_build.stderr)
        );
        let elf_run = Command::new(&fail_elf_bin)
            .output_retry()
            .expect("run assert_fail ELF");
        assert_eq!(
            elf_run.status.code(),
            Some(101),
            "self-hosted ELF assert should exit 101, got {:?}",
            elf_run.status
        );
        assert_eq!(
            String::from_utf8_lossy(&elf_run.stderr),
            "assertion failed\n",
            "self-hosted ELF assert stderr mismatch"
        );
    }

    // 3. Self-hosted WebAssembly backend: documented `unreachable` (0x00) trap contract
    let wasm_build = Command::new(stage1)
        .args(["build", "--emit=wasm"])
        .arg(&fail_src)
        .args(["-o"])
        .arg(&fail_wasm)
        .output_retry()
        .expect("stage1 build WASM assert_fail");
    assert!(
        wasm_build.status.success(),
        "Stage 1 WASM build failed:\n{}",
        String::from_utf8_lossy(&wasm_build.stderr)
    );
    let wasm_bytes = fs::read(&fail_wasm).expect("read assert_fail.wasm");
    assert!(wasm_bytes.starts_with(b"\0asm"), "invalid wasm header");
    // Sequence: i64.eqz (0x50), if void (0x04, 0x40), unreachable (0x00), end (0x0B)
    assert!(
        wasm_bytes.windows(5).any(|w| w == [0x50, 0x04, 0x40, 0x00, 0x0B]),
        "self-hosted WASM assert must emit `i64.eqz; if void; unreachable; end` trap sequence"
    );

    // Also verify Wasm assert(false) traps at runtime under Node.js
    if let Ok(node_check) = Command::new("node").arg("--version").output() {
        if node_check.status.success() {
            let script = format!(
                "const fs=require('fs');const b=fs.readFileSync({});WebAssembly.instantiate(b).then(m=>{{try{{m.instance.exports.main();process.exit(3);}}catch(e){{if(e instanceof WebAssembly.RuntimeError)process.exit(0);process.exit(4);}}}}).catch(e=>{{console.error(e);process.exit(5);}});",
                serde_json_escape(&fail_wasm.display().to_string())
            );
            let nrun = Command::new("node").args(["-e", &script]).output().expect("run node wasm trap");
            assert!(
                nrun.status.success(),
                "expected WebAssembly.RuntimeError trap on assert(false), got {:?}: {}",
                nrun.status.code(),
                String::from_utf8_lossy(&nrun.stderr)
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_shared_ir_rejects_unsupported_constructs_without_writing_output() {
    let dir = fresh_temp_dir("ir_reject_unsupported");
    let stage2 = build_stage2_in(&dir);

    // Previously-rejected typed constructs now lower cleanly on both native ELF64 and Wasm.
    let supported_cases: &[(&str, &str)] = &[
        ("ex_float.ichor", "fn main() { let x = 3.14; }\n"),
        ("ex_str.ichor", "fn main() { let s = \"hello\"; }\n"),
        ("ex_borrow.ichor", "fn main() { let x = 1; let r = &x; }\n"),
        ("ex_deref.ichor", "fn f(p: &i64) -> i64 { return *p; }\nfn main() {}\n"),
        ("ex_struct_lit.ichor", "struct S { a: i64 }\nfn main() { let s = S { a: 1 }; }\n"),
        ("ex_field.ichor", "struct S { a: i64 }\nfn f(s: S) -> i64 { return s.a; }\nfn main() {}\n"),
        ("ex_index.ichor", "fn main() { let a = [1, 2]; let x = a[0]; }\n"),
        ("ex_array_lit.ichor", "fn main() { let a = [1, 2, 3]; }\n"),
        ("ex_array_rep.ichor", "fn main() { let a = [0; 4]; }\n"),
        ("ex_cast.ichor", "fn main() { let x = 1 as u64; }\n"),
        ("non_ident_assign.ichor", "fn main() { let mut a = [1, 2]; a[0] = 3; }\n"),
        // SAFETY: Test fixture verifying extern declaration lowering in direct IR backends.
        ("top_extern.ichor", "extern \"C\" fn labs(x: i64) -> i64;\nfn main() {}\n"),
        ("top_static.ichor", "static G: i64 = 42;\nfn main() {}\n"),
        ("top_derive.ichor", "@derive(Copy)\nstruct D { x: i64 }\nfn main() {}\n"),
        ("top_empty_struct.ichor", "struct Empty {}\nfn main() {}\n"),
    ];

    for (name, src) in supported_cases {
        let src_path = dir.join(name);
        fs::write(&src_path, src).expect("write supported ir case");

        for (backend_flag, ext) in [("--backend=native", "out"), ("--backend=wasm", "wasm")] {
            let out_path = dir.join(format!("{}.{}", name, ext));
            let _ = fs::remove_file(&out_path);
            let res = Command::new(&stage2)
                .args(["build", backend_flag])
                .arg(&src_path)
                .args(["-o"])
                .arg(&out_path)
                .output_retry()
                .expect("run stage2 build on supported construct");

            assert!(
                res.status.success(),
                "{} with {} should now succeed for `{}`:\nstderr: {}",
                name,
                backend_flag,
                src.trim(),
                String::from_utf8_lossy(&res.stderr)
            );
            assert!(
                out_path.exists(),
                "output artifact `{}` must exist after successful build ({})",
                out_path.display(),
                backend_flag
            );
        }
    }

    // Invalid/unresolved programs must still fail cleanly without writing any output artifact.
    let invalid_cases: &[(&str, &str)] = &[
        ("bad_ident.ichor", "fn main() { let x = unknown_var_xyz; }\n"),
        ("bad_call.ichor", "fn main() { nonexistent_fn(1); }\n"),
    ];
    for (name, src) in invalid_cases {
        let src_path = dir.join(name);
        fs::write(&src_path, src).expect("write negative ir case");

        for (backend_flag, ext) in [("--backend=native", "out"), ("--backend=wasm", "wasm")] {
            let out_path = dir.join(format!("{}.{}", name, ext));
            let _ = fs::remove_file(&out_path);
            let res = Command::new(&stage2)
                .args(["build", backend_flag])
                .arg(&src_path)
                .args(["-o"])
                .arg(&out_path)
                .output_retry()
                .expect("run stage2 build on invalid construct");

            assert!(
                !res.status.success(),
                "{} with {} should have failed for `{}`",
                name,
                backend_flag,
                src.trim()
            );
            assert!(
                !out_path.exists(),
                "output artifact `{}` must not be created when lowering fails ({})",
                out_path.display(),
                backend_flag
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_shared_ir_parity_shadowing_abi_short_circuit_64bit_if_and_wasi() {
    let dir = fresh_temp_dir("ir_parity_all");
    let stage2 = build_stage2_in(&dir);

    let src_path = dir.join("parity_suite.ichor");
    let c_bin = dir.join("parity_c");
    let elf_bin = dir.join("parity_elf");
    let wasm_bin = dir.join("parity.wasm");

    fs::write(
        &src_path,
        r#"
fn sum8(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64 {
    return a + b * 2 + c * 3 + d * 4 + e * 5 + f * 6 + g * 7 + h * 8;
}

fn weighted7(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64) -> i64 {
    return a * 10 + b + c + d + e + f + g * 100;
}

fn boom() -> bool {
    assert(false);
    return true;
}

fn trace_bool(tag: i64, val: bool) -> bool {
    println_i64(tag);
    return val;
}

fn test_shadowing() -> i64 {
    let x = 10;
    let mut out = 0;
    if true {
        let x = 15;
        out += x;
        if true {
            let x = 30;
            out += x;
        }
        out += x;
    }
    let y = 1;
    if true {
        let y = 3;
        out += y;
    }
    return x + out + y;
}

fn main() -> i64 {
    // 1. Nested shadowed let bindings: x=10, out=15+30+15+3=63, y=1 -> 74
    println_i64(test_shadowing());

    // 2. 7 and 8 parameter calls + nested calls inside binary expressions (16-byte alignment)
    let v8 = sum8(1, 2, 3, 4, 5, 6, 7, 8);
    let v7 = weighted7(1, 2, 3, 4, 5, 6, 7);
    let nested = (sum8(1, 1, 1, 1, 1, 1, 1, 1) + weighted7(2, 0, 0, 0, 0, 0, 3))
        * (sum8(0, 0, 0, 0, 0, 0, 2, 1) - 10);
    println_i64(v8);
    println_i64(v7);
    println_i64(nested);

    // 3. Short-circuit && and || must skip RHS (boom() would trap if evaluated!)
    if false && boom() {
        println_i64(999);
    } else {
        println_i64(101);
    }
    if true || boom() {
        println_i64(102);
    } else {
        println_i64(999);
    }
    if true && trace_bool(201, true) {
        println_i64(202);
    }
    if false || trace_bool(203, false) {
        println_i64(999);
    } else {
        println_i64(204);
    }

    // 4. 64-bit if condition (lower 32 bits are zero)
    let high_bit = 1 << 32;
    if high_bit {
        println_i64(301);
    } else {
        println_i64(999);
    }

    // 5. print_i64 & println_i64 formatting (0, negative, large, i64::MIN)
    print_i64(0);
    print_i64(-42);
    println_i64(123456789012345);
    println_i64(-9223372036854775807 - 1);
    return 0;
}
"#,
    )
    .expect("write parity_suite.ichor");

    // Compile & run with C backend (reference)
    let cb = Command::new(&stage2)
        .args(["build", "--backend=c", "--opt=1"])
        .arg(&src_path)
        .args(["-o"])
        .arg(&c_bin)
        .output_retry()
        .expect("build parity C");
    assert!(cb.status.success(), "C build failed:\n{}", String::from_utf8_lossy(&cb.stderr));
    let crun = Command::new(&c_bin).output_retry().expect("run parity C");
    assert!(crun.status.success(), "C run failed: {:?}", crun.status);
    let expected_stdout = String::from_utf8_lossy(&crun.stdout).to_string();

    let expected_lines = "74\n204\n730\n4272\n101\n102\n201\n202\n203\n204\n301\n0-42123456789012345\n-9223372036854775808\n";
    assert_eq!(expected_stdout, expected_lines, "C reference output mismatch");

    // Compile & run with ELF64 backend
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let eb = Command::new(&stage2)
            .args(["build", "--backend=native"])
            .arg(&src_path)
            .args(["-o"])
            .arg(&elf_bin)
            .output_retry()
            .expect("build parity ELF64");
        assert!(eb.status.success(), "ELF64 build failed:\n{}", String::from_utf8_lossy(&eb.stderr));
        let erun = Command::new(&elf_bin).output_retry().expect("run parity ELF64");
        assert!(erun.status.success(), "ELF64 run failed: {:?}", erun.status);
        assert_eq!(
            String::from_utf8_lossy(&erun.stdout),
            expected_stdout,
            "ELF64 output must match C reference output"
        );
    }

    // Compile & run with Wasm backend via WASI (node:wasi)
    let wb = Command::new(&stage2)
        .args(["build", "--backend=wasm"])
        .arg(&src_path)
        .args(["-o"])
        .arg(&wasm_bin)
        .output_retry()
        .expect("build parity Wasm");
    assert!(wb.status.success(), "Wasm build failed:\n{}", String::from_utf8_lossy(&wb.stderr));
    let wbytes = fs::read(&wasm_bin).expect("read parity.wasm");
    assert!(wbytes.starts_with(b"\0asm\x01\0\0\0"));

    if let Ok(node_check) = Command::new("node").arg("--version").output() {
        if node_check.status.success() {
            let wasm_path_js = serde_json_escape(&wasm_bin.display().to_string());
            let wasi_script = format!(
                r#"const fs=require('fs');
const b=fs.readFileSync({wasm_path_js});
if(!WebAssembly.validate(b))process.exit(2);
(async()=>{{
  let WASI=null;
  try{{({{WASI}}=require('node:wasi'));}}catch{{}}
  if(WASI){{
    const wasi=new WASI({{version:'preview1',returnOnExit:true}});
    const imports=typeof wasi.getImportObject==='function'?wasi.getImportObject():{{wasi_snapshot_preview1:wasi.wasiImport}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    wasi.start(instance);
  }}else{{
    let mem=null;
    const imports={{wasi_snapshot_preview1:{{fd_write:(fd,iovs,iovs_len,nwritten)=>{{
      const dv=new DataView(mem.buffer);
      let total=0;
      for(let i=0;i<iovs_len;i++){{
        const ptr=dv.getUint32(iovs+i*8,true);
        const len=dv.getUint32(iovs+i*8+4,true);
        const bytes=new Uint8Array(mem.buffer,ptr,len);
        if(fd===1)fs.writeSync(1,bytes);
        else if(fd===2)fs.writeSync(2,bytes);
        total+=len;
      }}
      dv.setUint32(nwritten,total,true);
      return 0;
    }}}}}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    mem=instance.exports.memory;
    if(!mem||typeof instance.exports._start!=='function')process.exit(3);
    instance.exports._start();
  }}
}})().catch(e=>{{console.error(e);process.exit(4);}});"#
            );
            let mut wrun = Command::new("node")
                .args(["-e", &wasi_script])
                .output()
                .expect("run parity Wasm under WASI");
            if !wrun.status.success() {
                // Retry with `--experimental-wasi-unstable-preview1` for older Node 18 runners
                if let Ok(retry) = Command::new("node")
                    .args(["--experimental-wasi-unstable-preview1", "-e", &wasi_script])
                    .output()
                {
                    wrun = retry;
                }
            }
            assert!(
                wrun.status.success(),
                "Wasm WASI run failed ({:?}):\n{}",
                wrun.status.code(),
                String::from_utf8_lossy(&wrun.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&wrun.stdout),
                expected_stdout,
                "Wasm WASI output must match C reference output"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage1_opt0_bootstrap_no_overflow_trap() {
    let root = workspace_root();
    let dir = fresh_temp_dir("bootstrap_opt0");
    let compiler_entry = root.join("compiler/main.ichor");
    let stage1 = dir.join("ichorc_stage1_opt0");
    let stage2 = dir.join("ichorc_stage2_opt0");
    let stage1_c = dir.join("stage1_opt0.c");
    let stage2_c = dir.join("stage2_opt0.c");

    // Stage 0 -> Stage 1 with --opt=0 (enables Stage 0 checked-overflow traps)
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(stage1.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };
    if let Err(diags) = compile_file(&compiler_entry, &opts) {
        let content = fs::read_to_string(&compiler_entry).unwrap_or_default();
        panic!(
            "Stage 0 (--opt=0) failed to compile `{}`:\n{}",
            compiler_entry.display(),
            render_diagnostics(&compiler_entry.display().to_string(), &content, &diags)
        );
    }

    // Stage 1 (--opt=0) -> Stage 2 (--opt=0) must not trap with SIGILL (132)
    let s1_build = Command::new(&stage1)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--opt=0", "-o"])
        .arg(&stage2)
        .output_retry()
        .expect("stage1 opt0 build stage2");
    assert!(
        s1_build.status.success(),
        "Stage 1 (--opt=0) failed to build Stage 2 ({:?}):\n{}",
        s1_build.status,
        String::from_utf8_lossy(&s1_build.stderr)
    );

    // Fixed-point check: Stage 1 and Stage 2 emit identical C
    let e1 = Command::new(&stage1)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--emit=c", "-o"])
        .arg(&stage1_c)
        .output_retry()
        .expect("stage1 opt0 emit C");
    assert!(
        e1.status.success(),
        "Stage 1 emit C failed: {}",
        String::from_utf8_lossy(&e1.stderr)
    );

    let e2 = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--emit=c", "-o"])
        .arg(&stage2_c)
        .output_retry()
        .expect("stage2 opt0 emit C");
    assert!(
        e2.status.success(),
        "Stage 2 emit C failed: {}",
        String::from_utf8_lossy(&e2.stderr)
    );

    let c1 = fs::read(&stage1_c).expect("read stage1_opt0.c");
    let c2 = fs::read(&stage2_c).expect("read stage2_opt0.c");
    assert_eq!(
        c1, c2,
        "Stage 1 and Stage 2 (--opt=0) must emit bit-for-bit identical C"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_incremental_build_cache_key_and_runtime_invalidation() {
    let root = workspace_root();
    let dir = fresh_temp_dir("inc_build_key");
    let stage2 = build_stage2_in(&dir);
    let cache_dir = dir.join("cache");
    let cache_arg = format!("--cache-dir={}", cache_dir.display());

    let src = dir.join("prog.ichor");
    fs::write(
        &src,
        "fn main() -> i64 {\n    println_i64(42);\n    return 0;\n}\n",
    )
    .expect("write prog.ichor");

    let out_shared = dir.join("shared_out");

    // 1. Build with --backend=native -> cold miss -> warm hit
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let b1 = Command::new(&stage2)
            .args(["build", "--backend=native", "--incremental", &cache_arg])
            .arg(&src)
            .args(["-o"])
            .arg(&out_shared)
            .output_retry()
            .expect("native cold");
        assert!(
            b1.status.success(),
            "native cold failed: {}",
            String::from_utf8_lossy(&b1.stderr)
        );
        assert!(!String::from_utf8_lossy(&b1.stdout).contains("incremental cache hit"));

        let b2 = Command::new(&stage2)
            .args(["build", "--backend=native", "--incremental", &cache_arg])
            .arg(&src)
            .args(["-o"])
            .arg(&out_shared)
            .output_retry()
            .expect("native warm");
        assert!(b2.status.success());
        assert!(
            String::from_utf8_lossy(&b2.stdout).contains("incremental cache hit"),
            "expected native warm cache hit, got: {}",
            String::from_utf8_lossy(&b2.stdout)
        );
    }

    // 2. Same input and same output path, switched to --backend=c --opt=0 -> MUST MISS
    let c0 = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "--backend=c", "--opt=0", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&out_shared)
        .output_retry()
        .expect("c opt0");
    assert!(
        c0.status.success(),
        "c opt0 failed: {}",
        String::from_utf8_lossy(&c0.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&c0.stdout).contains("incremental cache hit"),
        "switching backend to C must not hit native cache"
    );

    // 3. Switch --opt=0 -> --opt=2 -> MUST MISS, then repeat --opt=2 -> MUST HIT
    let c2_cold = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "--backend=c", "--opt=2", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&out_shared)
        .output_retry()
        .expect("c opt2 cold");
    assert!(c2_cold.status.success());
    assert!(
        !String::from_utf8_lossy(&c2_cold.stdout).contains("incremental cache hit"),
        "changing --opt must invalidate incremental cache"
    );

    let c2_warm = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "--backend=c", "--opt=2", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&out_shared)
        .output_retry()
        .expect("c opt2 warm");
    assert!(c2_warm.status.success());
    assert!(
        String::from_utf8_lossy(&c2_warm.stdout).contains("incremental cache hit"),
        "repeated C --opt=2 build should hit cache, got: {}",
        String::from_utf8_lossy(&c2_warm.stdout)
    );

    // 4. Switch to --backend=wasm with same output path -> MUST MISS and write valid .wasm
    let w1 = Command::new(&stage2)
        .args(["build", "--backend=wasm", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&out_shared)
        .output_retry()
        .expect("wasm cold");
    assert!(
        w1.status.success(),
        "wasm cold failed: {}",
        String::from_utf8_lossy(&w1.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&w1.stdout).contains("incremental cache hit"),
        "switching to --backend=wasm must not hit C cache"
    );
    let wbytes = fs::read(&out_shared).expect("read shared_out as wasm");
    assert!(
        wbytes.starts_with(b"\0asm\x01\0\0\0"),
        "expected valid wasm header after backend switch"
    );

    // 5. Default output paths (a.wasm / a.out) must participate in incremental cache
    let default_work = dir.join("default_work");
    fs::create_dir_all(&default_work).expect("mkdir default_work");
    let def_w1 = Command::new(&stage2)
        .current_dir(&default_work)
        .args(["build", "--backend=wasm", "--incremental", &cache_arg])
        .arg(&src)
        .output_retry()
        .expect("default a.wasm cold");
    assert!(def_w1.status.success());
    assert!(!String::from_utf8_lossy(&def_w1.stdout).contains("incremental cache hit"));
    assert!(default_work.join("a.wasm").exists());

    let def_w2 = Command::new(&stage2)
        .current_dir(&default_work)
        .args(["build", "--backend=wasm", "--incremental", &cache_arg])
        .arg(&src)
        .output_retry()
        .expect("default a.wasm warm");
    assert!(def_w2.status.success());
    assert!(
        String::from_utf8_lossy(&def_w2.stdout).contains("incremental cache hit"),
        "default a.wasm build should hit cache on second run, got: {}",
        String::from_utf8_lossy(&def_w2.stdout)
    );

    // 6. `--emit=c --incremental` without `-o` writes to stdout and must never skip
    let emit_stdout_1 = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "--emit=c", "--incremental", &cache_arg])
        .arg(&src)
        .output_retry()
        .expect("emit c stdout 1");
    assert!(emit_stdout_1.status.success());
    let s1_out = String::from_utf8_lossy(&emit_stdout_1.stdout);
    assert!(s1_out.contains("ichor_fn_main") && !s1_out.contains("incremental cache hit"));

    let emit_stdout_2 = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "--emit=c", "--incremental", &cache_arg])
        .arg(&src)
        .output_retry()
        .expect("emit c stdout 2");
    assert!(emit_stdout_2.status.success());
    let s2_out = String::from_utf8_lossy(&emit_stdout_2.stdout);
    assert!(
        s2_out.contains("ichor_fn_main") && !s2_out.contains("incremental cache hit"),
        "--emit=c without -o must always emit C to stdout, never cache-skip"
    );

    // 7. Modifying runtime/ichor_rt.c (via ICHOR_RUNTIME_C) must invalidate C backend cache
    let rt_copy = dir.join("ichor_rt_copy.c");
    fs::copy(root.join("runtime/ichor_rt.c"), &rt_copy).expect("copy ichor_rt.c");
    let rt_out = dir.join("rt_bin");

    let rt_b1 = Command::new(&stage2)
        .env("ICHOR_RUNTIME_C", &rt_copy)
        .args(["build", "--backend=c", "--opt=1", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&rt_out)
        .output_retry()
        .expect("rt cold");
    assert!(
        rt_b1.status.success(),
        "rt cold failed: {}",
        String::from_utf8_lossy(&rt_b1.stderr)
    );
    assert!(!String::from_utf8_lossy(&rt_b1.stdout).contains("incremental cache hit"));

    let rt_b2 = Command::new(&stage2)
        .env("ICHOR_RUNTIME_C", &rt_copy)
        .args(["build", "--backend=c", "--opt=1", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&rt_out)
        .output_retry()
        .expect("rt warm");
    assert!(rt_b2.status.success());
    assert!(
        String::from_utf8_lossy(&rt_b2.stdout).contains("incremental cache hit"),
        "expected cache hit when ichor_rt.c is unchanged"
    );

    // Append a comment to ichor_rt_copy.c -> must invalidate cache!
    let mut rt_contents = fs::read_to_string(&rt_copy).expect("read rt_copy");
    rt_contents.push_str("\n/* cache invalidation probe */\n");
    fs::write(&rt_copy, rt_contents).expect("update rt_copy");

    let rt_b3 = Command::new(&stage2)
        .env("ICHOR_RUNTIME_C", &rt_copy)
        .args(["build", "--backend=c", "--opt=1", "--incremental", &cache_arg])
        .arg(&src)
        .args(["-o"])
        .arg(&rt_out)
        .output_retry()
        .expect("rt invalidated");
    assert!(
        rt_b3.status.success(),
        "rt rebuild failed: {}",
        String::from_utf8_lossy(&rt_b3.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&rt_b3.stdout).contains("incremental cache hit"),
        "modifying runtime/ichor_rt.c must invalidate C backend incremental cache"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_compound_assign_eval_order_parity_across_stage0_c_elf64_wasm() {
    let dir = fresh_temp_dir("compound_assign_order");
    let stage2 = build_stage2_in(&dir);

    let src_path = dir.join("compound_order.ichor");
    let s0_bin = dir.join("compound_s0");
    let c_bin = dir.join("compound_c");
    let elf_bin = dir.join("compound_elf");
    let wasm_bin = dir.join("compound.wasm");

    fs::write(
        &src_path,
        r#"
fn main() -> i64 {
    let mut x = 10;
    // SAFETY: local mutation test for compound assignment RHS-before-LHS order.
    x += unsafe { x = 100; 5 };
    println_i64(x);

    let mut y = 10;
    // SAFETY: local mutation test for non-commutative `-=`.
    y -= unsafe { y = 100; 5 };
    println_i64(y);

    let mut z = 10;
    // SAFETY: local mutation test for non-commutative `/=`.
    z /= unsafe { z = 100; 5 };
    println_i64(z);

    let mut p = 2;
    // SAFETY: local mutation test for `*=` with RHS side effect.
    p *= unsafe { p = 7; 3 };
    println_i64(p);

    let mut n = 1;
    // SAFETY: nested compound assignment inside RHS unsafe block.
    n += unsafe { n += 10; 5 };
    println_i64(n);

    return 0;
}
"#,
    )
    .expect("write compound_order.ichor");

    let expected = "105\n95\n20\n21\n16\n";

    // 1. Stage 0 reference
    compile_with_stage0(&src_path, &s0_bin);
    let s0_run = Command::new(&s0_bin).output_retry().expect("run stage0");
    assert!(s0_run.status.success(), "Stage 0 run failed: {:?}", s0_run.status);
    assert_eq!(
        String::from_utf8_lossy(&s0_run.stdout),
        expected,
        "Stage 0 compound assignment output mismatch"
    );

    // 2. Stage 2 C backend
    let cb = Command::new(&stage2)
        .args(["build", "--backend=c", "--opt=1"])
        .arg(&src_path)
        .args(["-o"])
        .arg(&c_bin)
        .output_retry()
        .expect("build C");
    assert!(
        cb.status.success(),
        "C build failed:\n{}",
        String::from_utf8_lossy(&cb.stderr)
    );
    let crun = Command::new(&c_bin).output_retry().expect("run C");
    assert!(crun.status.success(), "C run failed: {:?}", crun.status);
    assert_eq!(
        String::from_utf8_lossy(&crun.stdout),
        expected,
        "Stage 2 C backend compound assignment output must match Stage 0"
    );

    // 3. Stage 2 ELF64 backend
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        let eb = Command::new(&stage2)
            .args(["build", "--backend=native"])
            .arg(&src_path)
            .args(["-o"])
            .arg(&elf_bin)
            .output_retry()
            .expect("build ELF64");
        assert!(
            eb.status.success(),
            "ELF64 build failed:\n{}",
            String::from_utf8_lossy(&eb.stderr)
        );
        let erun = Command::new(&elf_bin).output_retry().expect("run ELF64");
        assert!(erun.status.success(), "ELF64 run failed: {:?}", erun.status);
        assert_eq!(
            String::from_utf8_lossy(&erun.stdout),
            expected,
            "Stage 2 ELF64 backend compound assignment output must match Stage 0"
        );
    }

    // 4. Stage 2 Wasm backend (executed under Node WASI)
    let wb = Command::new(&stage2)
        .args(["build", "--backend=wasm"])
        .arg(&src_path)
        .args(["-o"])
        .arg(&wasm_bin)
        .output_retry()
        .expect("build Wasm");
    assert!(
        wb.status.success(),
        "Wasm build failed:\n{}",
        String::from_utf8_lossy(&wb.stderr)
    );
    let wbytes = fs::read(&wasm_bin).expect("read compound.wasm");
    assert!(wbytes.starts_with(b"\0asm\x01\0\0\0"));

    if let Ok(node_check) = Command::new("node").arg("--version").output() {
        if node_check.status.success() {
            let wasm_path_js = serde_json_escape(&wasm_bin.display().to_string());
            let wasi_script = format!(
                r#"const fs=require('fs');
const b=fs.readFileSync({wasm_path_js});
if(!WebAssembly.validate(b))process.exit(2);
(async()=>{{
  let WASI=null;
  try{{({{WASI}}=require('node:wasi'));}}catch{{}}
  if(WASI){{
    const wasi=new WASI({{version:'preview1',returnOnExit:true}});
    const imports=typeof wasi.getImportObject==='function'?wasi.getImportObject():{{wasi_snapshot_preview1:wasi.wasiImport}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    wasi.start(instance);
  }}else{{
    let mem=null;
    const imports={{wasi_snapshot_preview1:{{fd_write:(fd,iovs,iovs_len,nwritten)=>{{
      const dv=new DataView(mem.buffer);
      let total=0;
      for(let i=0;i<iovs_len;i++){{
        const ptr=dv.getUint32(iovs+i*8,true);
        const len=dv.getUint32(iovs+i*8+4,true);
        const bytes=new Uint8Array(mem.buffer,ptr,len);
        if(fd===1)fs.writeSync(1,bytes);
        else if(fd===2)fs.writeSync(2,bytes);
        total+=len;
      }}
      dv.setUint32(nwritten,total,true);
      return 0;
    }}}}}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    mem=instance.exports.memory;
    if(!mem||typeof instance.exports._start!=='function')process.exit(3);
    instance.exports._start();
  }}
}})().catch(e=>{{console.error(e);process.exit(4);}});"#
            );
            let mut wrun = Command::new("node")
                .args(["-e", &wasi_script])
                .output()
                .expect("run compound Wasm under WASI");
            if !wrun.status.success() {
                if let Ok(retry) = Command::new("node")
                    .args(["--experimental-wasi-unstable-preview1", "-e", &wasi_script])
                    .output()
                {
                    wrun = retry;
                }
            }
            assert!(
                wrun.status.success(),
                "Wasm WASI run failed ({:?}):\n{}",
                wrun.status.code(),
                String::from_utf8_lossy(&wrun.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&wrun.stdout),
                expected,
                "Stage 2 Wasm backend compound assignment output must match Stage 0"
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_c_codegen_omits_included_stdlib_extern_prototypes() {
    let dir = fresh_temp_dir("stage2_stdlib_extern_omit");
    let stage2 = build_stage2_in(&dir);

    let src_path = dir.join("stdlib_extern.ichor");
    let out_c = dir.join("stdlib_extern.c");
    // SAFETY: Test fixture exercising extern FFI C prototype emission in Stage 2 codegen.
    let src = "\
// SAFETY: Standard C library `labs` declared in `<stdlib.h>`.
extern \"C\" fn labs(x: i64) -> i64;
// SAFETY: Standard C library `llabs` declared in `<stdlib.h>`.
extern \"C\" fn llabs(x: i64) -> i64;
// SAFETY: Custom non-stdlib extern function used only for emitted-C inspection.
extern \"C\" fn custom_ffi_add(a: i64, b: i64) -> i64;

fn main() -> i64 {
    // SAFETY: Calls are only emitted to C, never executed.
    let a = unsafe { labs(-42) };
    // SAFETY: Calls are only emitted to C, never executed.
    let b = unsafe { llabs(-7) };
    // SAFETY: Calls are only emitted to C, never executed.
    return unsafe { custom_ffi_add(a, b) };
}
";
    fs::write(&src_path, src).expect("write stdlib_extern.ichor");

    let emit = Command::new(&stage2)
        .args(["build"])
        .arg(&src_path)
        .args(["--emit=c", "-o"])
        .arg(&out_c)
        .output_retry()
        .expect("stage2 emit-c stdlib_extern.ichor");
    assert!(
        emit.status.success(),
        "Stage 2 failed to emit C for stdlib_extern.ichor:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&emit.stdout),
        String::from_utf8_lossy(&emit.stderr)
    );

    let emitted_c = fs::read_to_string(&out_c).expect("read stdlib_extern.c");
    assert!(
        !emitted_c.contains("extern int64_t labs(int64_t);"),
        "Stage 2 C codegen must not redeclare <stdlib.h> labs"
    );
    assert!(
        !emitted_c.contains("extern int64_t llabs(int64_t);"),
        "Stage 2 C codegen must not redeclare <stdlib.h> llabs"
    );
    assert!(
        emitted_c.contains("extern int64_t custom_ffi_add(int64_t, int64_t);"),
        "Stage 2 C codegen must emit prototype for non-stdlib extern FFI"
    );
    assert!(
        emitted_c.contains("labs("),
        "Stage 2 C codegen must still emit direct call to labs"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_typed_ir_elf64_and_wasm_ownership_sieve_and_opt_levels() {
    let dir = fresh_temp_dir("stage2_typed_ir_opt");
    let stage2 = build_stage2_in(&dir);
    let root = workspace_root();

    // 1. Verify ownership.ichor (structs, Box<T>, &mut, deref) and sieve.ichor (fixed arrays)
    //    compile & execute identically on native ELF64 and Wasm across --opt=0 and --opt=3.
    let samples: &[(&str, &str)] = &[
        ("examples/hello.ichor", "55"),
        ("examples/ownership.ichor", "350"),
        ("examples/sieve.ichor", "168"),
    ];
    for (rel, expected) in samples {
        let src = root.join(rel);
        let stem = Path::new(rel).file_stem().unwrap().to_str().unwrap();
        let elf_o0 = dir.join(format!("{}_o0.elf", stem));
        let elf_o3 = dir.join(format!("{}_o3.elf", stem));
        let wasm_o0 = dir.join(format!("{}_o0.wasm", stem));
        let wasm_o3 = dir.join(format!("{}_o3.wasm", stem));

        for (flag, opt, out) in [
            ("--backend=native", "--opt=0", &elf_o0),
            ("--backend=native", "--opt=3", &elf_o3),
            ("--backend=wasm", "--opt=0", &wasm_o0),
            ("--backend=wasm", "--opt=3", &wasm_o3),
        ] {
            let b = Command::new(&stage2)
                .args(["build", flag, opt])
                .arg(&src)
                .args(["-o"])
                .arg(out)
                .output_retry()
                .expect("run stage2 build");
            assert!(
                b.status.success(),
                "failed building {} {} {}: {}",
                rel,
                flag,
                opt,
                String::from_utf8_lossy(&b.stderr)
            );
        }

        let elf_b0 = fs::read(&elf_o0).expect("read elf o0");
        let elf_b3 = fs::read(&elf_o3).expect("read elf o3");
        assert_ne!(elf_b0, elf_b3, "{} ELF64 --opt=0 and --opt=3 must differ", rel);
        assert!(
            elf_b3.len() < elf_b0.len(),
            "{} ELF64 --opt=3 ({}B) should be smaller than --opt=0 ({}B)",
            rel,
            elf_b3.len(),
            elf_b0.len()
        );

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            for out in [&elf_o0, &elf_o3] {
                let run = Command::new(out).output_retry().expect("run elf");
                assert!(run.status.success(), "elf {} failed", out.display());
                assert_eq!(
                    String::from_utf8_lossy(&run.stdout).trim(),
                    *expected,
                    "elf {} output mismatch",
                    out.display()
                );
            }
        }

        if let Ok(node_check) = Command::new("node").arg("--version").output_retry() {
            if node_check.status.success() {
                for out in [&wasm_o0, &wasm_o3] {
                    let js = format!(
                        r#"const fs=require('fs');const b=fs.readFileSync({:?});
if(!WebAssembly.validate(b))process.exit(2);
let s='';const m=new WebAssembly.Module(b);
const i=new WebAssembly.Instance(m,{{wasi_snapshot_preview1:{{fd_write:(fd,iovs,len,nw)=>{{
const dv=new DataView(i.exports.memory.buffer),u8=new Uint8Array(i.exports.memory.buffer);
let tot=0;for(let k=0;k<len;k++){{const p=dv.getUint32(iovs+k*8,true),l=dv.getUint32(iovs+k*8+4,true);
s+=Buffer.from(u8.subarray(p,p+l)).toString('utf8');tot+=l;}}dv.setUint32(nw,tot,true);return 0;}}}}}});
i.exports._start();process.stdout.write(s);"#,
                        out.to_string_lossy()
                    );
                    let run = Command::new("node").args(["-e", &js]).output_retry().expect("run wasm");
                    assert!(
                        run.status.success(),
                        "wasm {} failed: {}",
                        out.display(),
                        String::from_utf8_lossy(&run.stderr)
                    );
                    assert_eq!(
                        String::from_utf8_lossy(&run.stdout).trim(),
                        *expected,
                        "wasm {} output mismatch",
                        out.display()
                    );
                }
            }
        }
    }

    // 2. Verify middle-end constant folding, algebraic simplification, copy prop, and DCE
    //    shrink BOTH ELF64 and Wasm outputs on a dedicated optimization benchmark.
    let opt_src = dir.join("opt_bench.ichor");
    fs::write(
        &opt_src,
        r#"
fn compute(x: i64) -> i64 {
    let a = (10 + 20) * 3 - 5;
    let b = a + 0;
    let dead = (100 * 200) + 300;
    let y = (x + 0) * 1;
    let z = y * 4;
    if false {
        return dead;
    }
    return b + z;
}
fn main() {
    let n = 7;
    println_i64(compute(n));
}
"#,
    )
    .expect("write opt_bench.ichor");

    let ob_elf0 = dir.join("opt_bench_o0.elf");
    let ob_elf3 = dir.join("opt_bench_o3.elf");
    let ob_wasm0 = dir.join("opt_bench_o0.wasm");
    let ob_wasm3 = dir.join("opt_bench_o3.wasm");
    for (flag, opt, out) in [
        ("--backend=native", "--opt=0", &ob_elf0),
        ("--backend=native", "--opt=3", &ob_elf3),
        ("--backend=wasm", "--opt=0", &ob_wasm0),
        ("--backend=wasm", "--opt=3", &ob_wasm3),
    ] {
        let b = Command::new(&stage2)
            .args(["build", flag, opt])
            .arg(&opt_src)
            .args(["-o"])
            .arg(out)
            .output_retry()
            .expect("build opt_bench");
        assert!(b.status.success(), "opt_bench {} {} failed", flag, opt);
    }
    let e0 = fs::read(&ob_elf0).unwrap();
    let e3 = fs::read(&ob_elf3).unwrap();
    let w0 = fs::read(&ob_wasm0).unwrap();
    let w3 = fs::read(&ob_wasm3).unwrap();
    assert!(e3.len() < e0.len(), "ELF64 opt=3 ({}B) must be < opt=0 ({}B)", e3.len(), e0.len());
    assert!(w3.len() < w0.len(), "Wasm opt=3 ({}B) must be < opt=0 ({}B)", w3.len(), w0.len());
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let r0 = Command::new(&ob_elf0).output_retry().unwrap();
        let r3 = Command::new(&ob_elf3).output_retry().unwrap();
        assert_eq!(String::from_utf8_lossy(&r0.stdout).trim(), "113");
        assert_eq!(String::from_utf8_lossy(&r3.stdout).trim(), "113");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_shared_runtime_sqlite_demo_and_frontend_parity() {
    let dir = fresh_temp_dir("stage2_shared_rt_frontend");
    let stage2 = build_stage2_in(&dir);
    let root = workspace_root();

    // 1. Stage 2 C backend links runtime/ichor_eco_rt.c + shared runtime/*.c and runs sqlite_demo.ichor
    let sqlite_bin = dir.join("sqlite_demo_stage2");
    let build_sqlite = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "examples/ecosystem/sqlite_demo.ichor", "--backend=c", "-o"])
        .arg(&sqlite_bin)
        .output_retry()
        .expect("stage2 build sqlite_demo");
    assert!(
        build_sqlite.status.success(),
        "Stage 2 C backend failed on sqlite_demo.ichor:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_sqlite.stdout),
        String::from_utf8_lossy(&build_sqlite.stderr)
    );
    let run_sqlite = Command::new(&sqlite_bin)
        .output_retry()
        .expect("run sqlite_demo_stage2");
    assert!(run_sqlite.status.success(), "sqlite_demo_stage2 exited non-zero");
    assert_eq!(String::from_utf8_lossy(&run_sqlite.stdout).trim(), "150");

    // 2. Frontend syntax parity: log_metrics and task_cli parse & type-check cleanly via Stage 2 `check`
    for rel in [
        "examples/log_metrics/src/main.ichor",
        "examples/task_cli/src/main.ichor",
    ] {
        let chk = Command::new(&stage2)
            .current_dir(&root)
            .args(["check", rel])
            .output_retry()
            .expect("stage2 check");
        assert!(
            chk.status.success(),
            "Stage 2 check failed on {}:\nstderr: {}",
            rel,
            String::from_utf8_lossy(&chk.stderr)
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage2_elf64_wasm_memset_width_rdx_liveness_and_memory_grow() {
    let dir = fresh_temp_dir("elf_wasm_memset_rdx_grow");
    let stage2 = build_stage2_in(&dir);

    let src_path = dir.join("backend_parity.ichor");
    fs::write(
        &src_path,
        r#"
struct Pair {
    x: i64,
    y: i64,
}

struct Chunk64 {
    a: i64,
    b: i64,
    c: i64,
    d: i64,
    e: i64,
    f: i64,
    g: i64,
    h: i64,
}

fn test_u8_repeat_32() -> i64 {
    let guard_before: i64 = 123456789;
    let a = [1 as u8; 32];
    let guard_after: i64 = 987654321;
    let mut sum: i64 = 0;
    let mut i: i64 = 0;
    while i < 32 {
        sum = sum + (a[i] as i64);
        i = i + 1;
    }
    if guard_before != 123456789 || guard_after != 987654321 {
        return -1;
    }
    return sum;
}

fn test_u8_repeat_8() -> i64 {
    let a = [7 as u8; 8];
    let mut i: i64 = 0;
    let mut sum: i64 = 0;
    while i < 8 {
        if (a[i] as i64) != 7 {
            return -1;
        }
        sum = sum + (a[i] as i64);
        i = i + 1;
    }
    return sum;
}

fn test_u16_u32_i64_repeats() -> i64 {
    let g0: i64 = 111111;
    let a16 = [1234 as u16; 16];
    let a32 = [100000 as u32; 8];
    let a64 = [42; 4];
    let g1: i64 = 222222;
    if g0 != 111111 || g1 != 222222 {
        return -1;
    }
    let mut sum: i64 = 0;
    let mut i: i64 = 0;
    while i < 16 {
        sum = sum + (a16[i] as i64);
        i = i + 1;
    }
    i = 0;
    while i < 8 {
        sum = sum + (a32[i] as i64);
        i = i + 1;
    }
    i = 0;
    while i < 4 {
        sum = sum + a64[i];
        i = i + 1;
    }
    return sum;
}

fn test_compound_div_rem() -> i64 {
    let mut s = Pair { x: 84, y: 37 };
    s.x /= 2;
    s.y %= 5;
    let mut t = Pair { x: 100, y: 23 };
    t.x /= 4;
    t.x %= 7;
    t.y %= 6;
    return s.x * 1000 + s.y * 100 + t.x * 10 + t.y;
}

fn test_box_new_grow() -> i64 {
    let mut i: i64 = 0;
    let mut acc: i64 = 0;
    while i < 9000 {
        let b = box_new(Chunk64 {
            a: i,
            b: 1,
            c: 2,
            d: 3,
            e: 4,
            f: 5,
            g: 6,
            h: 7,
        });
        if i == 0 || i == 4500 || i == 8999 {
            acc = acc + b.a + b.h;
        }
        i = i + 1;
    }
    return acc;
}

fn main() -> i64 {
    println_i64(test_u8_repeat_32());
    println_i64(test_u8_repeat_8());
    println_i64(test_u16_u32_i64_repeats());
    println_i64(test_compound_div_rem());
    println_i64(test_box_new_grow());
    return 0;
}
"#,
    )
    .expect("write backend_parity.ichor");

    // 1. C reference backend
    let c_bin = dir.join("parity_c");
    let cb = Command::new(&stage2)
        .args(["build", "--backend=c", "--opt=1"])
        .arg(&src_path)
        .args(["-o"])
        .arg(&c_bin)
        .output_retry()
        .expect("build parity C");
    assert!(cb.status.success(), "C build failed:\n{}", String::from_utf8_lossy(&cb.stderr));
    let crun = Command::new(&c_bin).output_retry().expect("run parity C");
    assert!(crun.status.success(), "C run failed: {:?}", crun.status);
    let expected_stdout = String::from_utf8_lossy(&crun.stdout).to_string();
    // 32, 56, 16*1234 + 8*100000 + 4*42 = 19744 + 800000 + 168 = 819912,
    // 42*1000 + 2*100 + 4*10 + 5 = 42245,
    // (0+7) + (4500+7) + (8999+7) = 13520
    assert_eq!(
        expected_stdout,
        "32\n56\n819912\n42245\n13520\n",
        "C reference output mismatch"
    );

    // 2. Native ELF64 backend at --opt=0 and --opt=2
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        for opt in ["--opt=0", "--opt=2"] {
            let elf_bin = dir.join(format!("parity_elf_{}", opt.trim_start_matches("--opt=")));
            let eb = Command::new(&stage2)
                .args(["build", "--backend=native", opt])
                .arg(&src_path)
                .args(["-o"])
                .arg(&elf_bin)
                .output_retry()
                .expect("build parity ELF64");
            assert!(
                eb.status.success(),
                "ELF64 {} build failed:\n{}",
                opt,
                String::from_utf8_lossy(&eb.stderr)
            );
            let erun = Command::new(&elf_bin).output_retry().expect("run parity ELF64");
            assert!(
                erun.status.success(),
                "ELF64 {} run failed: {:?}",
                opt,
                erun.status
            );
            assert_eq!(
                String::from_utf8_lossy(&erun.stdout),
                expected_stdout,
                "ELF64 {} output must match C reference",
                opt
            );
        }
    }

    // 3. Wasm backend at --opt=0 and --opt=2
    for opt in ["--opt=0", "--opt=2"] {
        let wasm_bin = dir.join(format!("parity_wasm_{}.wasm", opt.trim_start_matches("--opt=")));
        let wb = Command::new(&stage2)
            .args(["build", "--backend=wasm", opt])
            .arg(&src_path)
            .args(["-o"])
            .arg(&wasm_bin)
            .output_retry()
            .expect("build parity Wasm");
        assert!(
            wb.status.success(),
            "Wasm {} build failed:\n{}",
            opt,
            String::from_utf8_lossy(&wb.stderr)
        );
        let wbytes = fs::read(&wasm_bin).expect("read parity_wasm.wasm");
        assert!(wbytes.starts_with(b"\0asm\x01\0\0\0"));

        if let Ok(node_check) = Command::new("node").arg("--version").output() {
            if node_check.status.success() {
                let wasm_path_js = serde_json_escape(&wasm_bin.display().to_string());
                let wasi_script = format!(
                    r#"const fs=require('fs');
const b=fs.readFileSync({wasm_path_js});
if(!WebAssembly.validate(b))process.exit(2);
(async()=>{{
  let WASI=null;
  try{{({{WASI}}=require('node:wasi'));}}catch{{}}
  if(WASI){{
    const wasi=new WASI({{version:'preview1',returnOnExit:true}});
    const imports=typeof wasi.getImportObject==='function'?wasi.getImportObject():{{wasi_snapshot_preview1:wasi.wasiImport}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    wasi.start(instance);
    if(!instance.exports.memory||instance.exports.memory.buffer.byteLength<=16*65536){{
      console.error('expected memory.grow beyond 16 pages, got',instance.exports.memory&&instance.exports.memory.buffer.byteLength);
      process.exit(5);
    }}
  }}else{{
    let mem=null;
    const imports={{wasi_snapshot_preview1:{{fd_write:(fd,iovs,iovs_len,nwritten)=>{{
      const dv=new DataView(mem.buffer);
      let total=0;
      for(let i=0;i<iovs_len;i++){{
        const ptr=dv.getUint32(iovs+i*8,true);
        const len=dv.getUint32(iovs+i*8+4,true);
        const bytes=new Uint8Array(mem.buffer,ptr,len);
        if(fd===1)fs.writeSync(1,bytes);
        else if(fd===2)fs.writeSync(2,bytes);
        total+=len;
      }}
      dv.setUint32(nwritten,total,true);
      return 0;
    }}}}}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    mem=instance.exports.memory;
    if(!mem||typeof instance.exports._start!=='function')process.exit(3);
    instance.exports._start();
    if(mem.buffer.byteLength<=16*65536){{
      console.error('expected memory.grow beyond 16 pages, got',mem.buffer.byteLength);
      process.exit(5);
    }}
  }}
}})().catch(e=>{{console.error(e);process.exit(4);}});"#
                );
                let wrun = Command::new("node")
                    .args(["-e", &wasi_script])
                    .output()
                    .expect("run parity Wasm under WASI");
                assert!(
                    wrun.status.success(),
                    "Wasm {} WASI run failed ({:?}):\n{}",
                    opt,
                    wrun.status.code(),
                    String::from_utf8_lossy(&wrun.stderr)
                );
                assert_eq!(
                    String::from_utf8_lossy(&wrun.stdout),
                    expected_stdout,
                    "Wasm {} WASI output must match C reference",
                    opt
                );
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_stage1_opt_branch_invalidation_type_guards_and_div_trap_parity() {
    let dir = fresh_temp_dir("stage1_opt_soundness");
    let stage1 = cached_stage1();

    // 1. Branch invalidation (if-expression, short-circuit && and ||) + narrow/unsigned int parity
    //    Stage 1 ichorc must produce identical runtime output at --opt=0 and --opt=2 on both
    //    native ELF64 and WebAssembly.
    let parity_src = dir.join("opt_soundness_parity.ichor");
    fs::write(
        &parity_src,
        r#"
fn test_if_expr_mut(flag: bool) -> i64 {
    let mut x = 10;
    let r = if flag {
        x = 20;
        1
    } else {
        2
    };
    return x + r;
}

fn test_if_expr_else_mut(flag: bool) -> i64 {
    let mut x = 10;
    let r = if flag {
        2
    } else {
        x = 20;
        1
    };
    return x + r;
}

fn test_and_mut(flag: bool, inner: bool) -> i64 {
    let mut x = 10;
    let ok = flag && (if inner {
        x = 20;
        true
    } else {
        false
    });
    if ok {
        return x + 1;
    }
    return x;
}

fn test_or_mut(flag: bool, inner: bool) -> i64 {
    let mut x = 10;
    let ok = flag || (if inner {
        x = 20;
        true
    } else {
        false
    });
    if ok {
        return x + 1;
    }
    return x;
}

fn main() -> i64 {
    // Exact reproduction cases (must return 21, not 11)
    println_i64(test_if_expr_mut(true));
    println_i64(test_if_expr_mut(false));
    println_i64(test_if_expr_else_mut(false));
    println_i64(test_if_expr_else_mut(true));
    println_i64(test_and_mut(true, true));
    println_i64(test_and_mut(false, true));
    println_i64(test_or_mut(false, true));
    println_i64(test_or_mut(true, true));

    // Narrow signed and unsigned integer constant expressions & casts
    let i8_sum: i8 = (10 as i8) + (20 as i8);
    let i8_ovf: i8 = (100 as i8) + (100 as i8);
    let i8_wrap: i8 = ((100 as i8) + (100 as i8)) as i8;
    let i8_neg_min: i8 = -(-128 as i8);
    let i16_neg: i16 = -(5 as i16);
    let i8_shl_ok: i8 = (1 as i8) << 2;
    let i8_shl_wide: i8 = (1 as i8) << 8;
    let u8_cast: u8 = (-1 as u8);
    let u16_cast: u16 = (-1 as u16);
    let u32_cast: u32 = (-1 as u32);
    let u8_sum: u8 = (200 as u8) + (100 as u8);
    let u8_cmp: bool = (255 as u8) > (1 as u8);
    let u64_cmp: bool = (-1 as u64) > (1 as u64);

    println_i64(i8_sum as i64);
    println_i64(i8_ovf as i64);
    println_i64(i8_wrap as i64);
    println_i64(i8_neg_min as i64);
    println_i64(i16_neg as i64);
    println_i64(i8_shl_ok as i64);
    println_i64(i8_shl_wide as i64);
    println_i64(u8_cast as i64);
    println_i64(u16_cast as i64);
    println_i64(u32_cast as i64);
    println_i64(u8_sum as i64);
    if u8_cmp { println_i64(1); } else { println_i64(0); }
    if u64_cmp { println_i64(1); } else { println_i64(0); }
    return 0;
}
"#,
    )
    .expect("write opt_soundness_parity.ichor");

    let run_wasm_node = |wasm_path: &Path| -> std::process::Output {
        let js = format!(
            r#"const fs=require('fs');const b=fs.readFileSync({:?});
if(!WebAssembly.validate(b))process.exit(2);
let s='';const m=new WebAssembly.Module(b);
const i=new WebAssembly.Instance(m,{{wasi_snapshot_preview1:{{fd_write:(fd,iovs,len,nw)=>{{
const dv=new DataView(i.exports.memory.buffer),u8=new Uint8Array(i.exports.memory.buffer);
let tot=0;for(let k=0;k<len;k++){{const p=dv.getUint32(iovs+k*8,true),l=dv.getUint32(iovs+k*8+4,true);
s+=Buffer.from(u8.subarray(p,p+l)).toString('utf8');tot+=l;}}dv.setUint32(nw,tot,true);return 0;}}}}}});
i.exports._start();process.stdout.write(s);"#,
            wasm_path.to_string_lossy()
        );
        Command::new("node")
            .args(["-e", &js])
            .output_retry()
            .expect("run wasm via node")
    };

    let elf_o0 = dir.join("parity_o0.elf");
    let elf_o2 = dir.join("parity_o2.elf");
    let wasm_o0 = dir.join("parity_o0.wasm");
    let wasm_o2 = dir.join("parity_o2.wasm");

    for (flag, opt, out) in [
        ("--backend=native", "--opt=0", &elf_o0),
        ("--backend=native", "--opt=2", &elf_o2),
        ("--backend=wasm", "--opt=0", &wasm_o0),
        ("--backend=wasm", "--opt=2", &wasm_o2),
    ] {
        let b = Command::new(stage1)
            .args(["build", flag, opt])
            .arg(&parity_src)
            .args(["-o"])
            .arg(out)
            .output_retry()
            .expect("stage1 build opt_soundness_parity");
        assert!(
            b.status.success(),
            "stage1 failed building parity {} {}: {}",
            flag,
            opt,
            String::from_utf8_lossy(&b.stderr)
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let r0 = Command::new(&elf_o0).output_retry().expect("run elf o0");
        let r2 = Command::new(&elf_o2).output_retry().expect("run elf o2");
        assert!(r0.status.success(), "elf o0 failed: {:?}", r0.status);
        assert!(r2.status.success(), "elf o2 failed: {:?}", r2.status);
        let out0 = String::from_utf8_lossy(&r0.stdout);
        let out2 = String::from_utf8_lossy(&r2.stdout);
        assert_eq!(out0, out2, "ELF64 --opt=0 and --opt=2 output diverged");
        let lines: Vec<&str> = out2.lines().collect();
        assert_eq!(lines[0], "21", "if-expr mutation (true) must return 21");
        assert_eq!(lines[1], "12", "if-expr mutation (false) must return 12");
        assert_eq!(lines[2], "21", "if-expr else mutation (false) must return 21");
        assert_eq!(lines[3], "12", "if-expr else mutation (true) must return 12");
        assert_eq!(lines[4], "21", "short-circuit && mutation (true) must return 21");
        assert_eq!(lines[5], "10", "short-circuit && mutation (false) must return 10");
        assert_eq!(lines[6], "21", "short-circuit || mutation (false) must return 21");
        assert_eq!(lines[7], "11", "short-circuit || mutation (true) must return 11");
    }

    if let Ok(node_check) = Command::new("node").arg("--version").output_retry() {
        if node_check.status.success() {
            let r0 = run_wasm_node(&wasm_o0);
            let r2 = run_wasm_node(&wasm_o2);
            assert!(
                r0.status.success(),
                "wasm o0 failed: {}",
                String::from_utf8_lossy(&r0.stderr)
            );
            assert!(
                r2.status.success(),
                "wasm o2 failed: {}",
                String::from_utf8_lossy(&r2.stderr)
            );
            let out0 = String::from_utf8_lossy(&r0.stdout);
            let out2 = String::from_utf8_lossy(&r2.stdout);
            assert_eq!(out0, out2, "Wasm --opt=0 and --opt=2 output diverged");
            let lines: Vec<&str> = out2.lines().collect();
            assert_eq!(lines[0], "21", "wasm if-expr mutation (true) must return 21");
            assert_eq!(lines[4], "21", "wasm short-circuit && mutation (true) must return 21");
            assert_eq!(lines[6], "21", "wasm short-circuit || mutation (false) must return 21");
        }
    }

    // 2. Signed i64::MIN / -1 and i64::MIN % -1 must NOT be eliminated by DCE or `* 0`
    let div_trap_src = dir.join("div_min_trap.ichor");
    fs::write(
        &div_trap_src,
        r#"
fn trigger_div(v: i64) -> i64 {
    let dead = v / -1;
    return (v / -1) * 0;
}
fn main() -> i64 {
    let min_i64 = (-9223372036854775807) - 1;
    println_i64(trigger_div(min_i64));
    return 0;
}
"#,
    )
    .expect("write div_min_trap.ichor");

    let rem_trap_src = dir.join("rem_min_trap.ichor");
    fs::write(
        &rem_trap_src,
        r#"
fn trigger_rem(v: i64) -> i64 {
    let dead = v % -1;
    return (v % -1) * 0;
}
fn main() -> i64 {
    let min_i64 = (-9223372036854775807) - 1;
    println_i64(trigger_rem(min_i64));
    return 0;
}
"#,
    )
    .expect("write rem_min_trap.ichor");

    for (name, src, wasm_must_trap) in [
        ("div_min", &div_trap_src, true),
        ("rem_min", &rem_trap_src, false),
    ] {
        let t_elf_o0 = dir.join(format!("{}_o0.elf", name));
        let t_elf_o2 = dir.join(format!("{}_o2.elf", name));
        let t_wasm_o0 = dir.join(format!("{}_o0.wasm", name));
        let t_wasm_o2 = dir.join(format!("{}_o2.wasm", name));

        for (flag, opt, out) in [
            ("--backend=native", "--opt=0", &t_elf_o0),
            ("--backend=native", "--opt=2", &t_elf_o2),
            ("--backend=wasm", "--opt=0", &t_wasm_o0),
            ("--backend=wasm", "--opt=2", &t_wasm_o2),
        ] {
            let b = Command::new(stage1)
                .args(["build", flag, opt])
                .arg(src)
                .args(["-o"])
                .arg(out)
                .output_retry()
                .expect("stage1 build trap test");
            assert!(
                b.status.success(),
                "stage1 failed building {} {} {}: {}",
                name,
                flag,
                opt,
                String::from_utf8_lossy(&b.stderr)
            );
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let r0 = Command::new(&t_elf_o0).output_retry().expect("run trap elf o0");
            let r2 = Command::new(&t_elf_o2).output_retry().expect("run trap elf o2");
            assert!(!r0.status.success(), "ELF64 {} --opt=0 must trap", name);
            assert!(
                !r2.status.success(),
                "ELF64 {} --opt=2 must preserve trap (not eliminated by DCE or * 0)",
                name
            );
        }

        if let Ok(node_check) = Command::new("node").arg("--version").output_retry() {
            if node_check.status.success() {
                let r0 = run_wasm_node(&t_wasm_o0);
                let r2 = run_wasm_node(&t_wasm_o2);
                assert_eq!(
                    r0.status.success(),
                    r2.status.success(),
                    "Wasm {} --opt=0 and --opt=2 trap behavior must match",
                    name
                );
                if wasm_must_trap {
                    assert!(
                        !r2.status.success(),
                        "Wasm {} --opt=2 must preserve signed division overflow trap",
                        name
                    );
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_opt_ir_unit_float_guards_type_folding_and_purity() {
    let root = workspace_root();
    let dir = fresh_temp_dir("opt_ir_unit");
    let stage1 = cached_stage1();

    // 1. Direct IR-level unit test of compiler/opt.ichor verifying:
    //    - Float (f32/f64) same-local x-x and comparisons are NEVER folded to ir_ex_const
    //    - i64 same-local identities still fold
    //    - Unsigned binary/unary ops are not mis-folded as signed 64-bit
    //    - Narrow signed integer ops respect width bounds
    //    - opt_expr_is_pure returns false for signed div/rem by -1
    let unit_src = dir.join("opt_ir_unit.ichor");
    let unit_bin = dir.join("opt_ir_unit_bin");
    fs::write(
        &unit_src,
        r#"
import compiler::buf;
import compiler::ir;
import compiler::opt;

fn add_test_fn(m: &mut IrModule, nlocals: i64, blk_id: i64) -> i64 {
    let meta_start = m.local_meta_count;
    let mut i = 0;
    while i < nlocals {
        ib_push(&mut m.local_meta, ir_ty_i64());
        ib_push(&mut m.local_meta, i * 8);
        ib_push(&mut m.local_meta, 8);
        ib_push(&mut m.local_meta, 0);
        m.local_meta_count += 1;
        i += 1;
    }
    let fidx = m.fn_count;
    ib_push(&mut m.fns, 0);
    ib_push(&mut m.fns, 0);
    ib_push(&mut m.fns, nlocals);
    ib_push(&mut m.fns, nlocals);
    ib_push(&mut m.fns, ir_ty_i64());
    ib_push(&mut m.fns, blk_id);
    ib_push(&mut m.fns, meta_start);
    ib_push(&mut m.fns, nlocals * 8);
    ib_push(&mut m.fns, 0);
    m.fn_count += 1;
    return fidx;
}

fn mk_bin_local(m: &mut IrModule, op: i64, slot: i64, op_ty: i64, res_ty: i64) -> i64 {
    let l = ir_add_ex(&mut *m, ir_ex_local(), slot, 0, 0, op_ty);
    let r = ir_add_ex(&mut *m, ir_ex_local(), slot, 0, 0, op_ty);
    return ir_add_ex(&mut *m, ir_ex_binary(), op, l, r, res_ty);
}

fn mk_bin_const(m: &mut IrModule, op: i64, lv: i64, rv: i64, op_ty: i64, res_ty: i64) -> i64 {
    let l = ir_add_ex(&mut *m, ir_ex_const(), lv, 0, 0, op_ty);
    let r = ir_add_ex(&mut *m, ir_ex_const(), rv, 0, 0, op_ty);
    return ir_add_ex(&mut *m, ir_ex_binary(), op, l, r, res_ty);
}

fn mk_un_const(m: &mut IrModule, op: i64, v: i64, ty: i64) -> i64 {
    let inner = ir_add_ex(&mut *m, ir_ex_const(), v, 0, 0, ty);
    return ir_add_ex(&mut *m, ir_ex_unary(), op, inner, 0, ty);
}

fn main() -> i64 {
    let mut m = ir_new();

    // Build expressions to test under ir_optimize(&mut m, 2)
    // Float same-local operations (slot 0 = f64, slot 1 = f32)
    let f64_sub = mk_bin_local(&mut m, ir_bin_sub(), 0, ir_ty_f64(), ir_ty_f64());
    let f64_eq = mk_bin_local(&mut m, ir_bin_eq(), 0, ir_ty_f64(), ir_ty_bool());
    let f64_ne = mk_bin_local(&mut m, ir_bin_ne(), 0, ir_ty_f64(), ir_ty_bool());
    let f64_lt = mk_bin_local(&mut m, ir_bin_lt(), 0, ir_ty_f64(), ir_ty_bool());
    let f64_le = mk_bin_local(&mut m, ir_bin_le(), 0, ir_ty_f64(), ir_ty_bool());
    let f64_gt = mk_bin_local(&mut m, ir_bin_gt(), 0, ir_ty_f64(), ir_ty_bool());
    let f64_ge = mk_bin_local(&mut m, ir_bin_ge(), 0, ir_ty_f64(), ir_ty_bool());
    let f32_eq = mk_bin_local(&mut m, ir_bin_eq(), 1, ir_ty_f32(), ir_ty_bool());

    // Valid i64 same-local identities must still fold
    let i64_sub = mk_bin_local(&mut m, ir_bin_sub(), 2, ir_ty_i64(), ir_ty_i64());
    let i64_eq = mk_bin_local(&mut m, ir_bin_eq(), 2, ir_ty_i64(), ir_ty_bool());

    // Unsigned & narrow integer folding
    let u64_gt = mk_bin_const(&mut m, ir_bin_gt(), -1, 1, ir_ty_u64(), ir_ty_bool());
    let u8_add = mk_bin_const(&mut m, ir_bin_add(), 200, 100, ir_ty_u8(), ir_ty_u8());
    let i8_ok = mk_bin_const(&mut m, ir_bin_add(), 10, 20, ir_ty_i8(), ir_ty_i8());
    let i8_ovf = mk_bin_const(&mut m, ir_bin_add(), 100, 100, ir_ty_i8(), ir_ty_i8());
    let i8_neg_ok = mk_un_const(&mut m, ir_un_neg(), 5, ir_ty_i8());
    let i8_neg_ovf = mk_un_const(&mut m, ir_un_neg(), -128, ir_ty_i8());
    let u8_neg = mk_un_const(&mut m, ir_un_neg(), 5, ir_ty_u8());

    // Purity checks for signed div/rem by -1
    let d1_l = ir_add_ex(&mut m, ir_ex_local(), 2, 0, 0, ir_ty_i64());
    let d1_r = ir_add_ex(&mut m, ir_ex_const(), -1, 0, 0, ir_ty_i64());
    let s_div_neg1 = ir_add_ex(&mut m, ir_ex_binary(), ir_bin_div(), d1_l, d1_r, ir_ty_i64());

    let r1_l = ir_add_ex(&mut m, ir_ex_local(), 2, 0, 0, ir_ty_i64());
    let r1_r = ir_add_ex(&mut m, ir_ex_const(), -1, 0, 0, ir_ty_i64());
    let s_rem_neg1 = ir_add_ex(&mut m, ir_ex_binary(), ir_bin_rem(), r1_l, r1_r, ir_ty_i64());

    let d2_l = ir_add_ex(&mut m, ir_ex_local(), 2, 0, 0, ir_ty_i64());
    let d2_r = ir_add_ex(&mut m, ir_ex_const(), 2, 0, 0, ir_ty_i64());
    let s_div_two = ir_add_ex(&mut m, ir_ex_binary(), ir_bin_div(), d2_l, d2_r, ir_ty_i64());

    if opt_expr_is_pure(&m, s_div_neg1) { return 1; }
    if opt_expr_is_pure(&m, s_rem_neg1) { return 2; }
    if !opt_expr_is_pure(&m, s_div_two) { return 3; }

    // Wrap expressions in print statements so DCE keeps them alive and optimizer folds them
    let start = m.idx_list.len;
    let mut cnt = 0;
    let exprs_to_keep = [
        f64_sub, f64_eq, f64_ne, f64_lt, f64_le, f64_gt, f64_ge, f32_eq,
        i64_sub, i64_eq, u64_gt, u8_add, i8_ok, i8_ovf, i8_neg_ok, i8_neg_ovf, u8_neg
    ];
    let mut idx = 0;
    while idx < 17 {
        let pe = ir_add_ex(&mut m, ir_ex_print(), exprs_to_keep[idx], 1, 0, ir_ty_void());
        let st = ir_add_st(&mut m, ir_st_expr(), pe, 0, 0, 0);
        ib_push(&mut m.idx_list, st);
        cnt += 1;
        idx += 1;
    }
    let blk = ir_add_blk(&mut m, start, cnt, -1);
    add_test_fn(&mut m, 3, blk);

    ir_optimize(&mut m, 2);

    // Float expressions must remain ir_ex_binary (never folded to ir_ex_const)
    if ir_ex_kind(&m, f64_sub) != ir_ex_binary() { return 10; }
    if ir_ex_kind(&m, f64_eq) != ir_ex_binary() { return 11; }
    if ir_ex_kind(&m, f64_ne) != ir_ex_binary() { return 12; }
    if ir_ex_kind(&m, f64_lt) != ir_ex_binary() { return 13; }
    if ir_ex_kind(&m, f64_le) != ir_ex_binary() { return 14; }
    if ir_ex_kind(&m, f64_gt) != ir_ex_binary() { return 15; }
    if ir_ex_kind(&m, f64_ge) != ir_ex_binary() { return 16; }
    if ir_ex_kind(&m, f32_eq) != ir_ex_binary() { return 17; }

    // i64 same-local identities must still fold
    if ir_ex_kind(&m, i64_sub) != ir_ex_const() || ir_ex_a(&m, i64_sub) != 0 { return 20; }
    if ir_ex_kind(&m, i64_eq) != ir_ex_const() || ir_ex_a(&m, i64_eq) != 1 { return 21; }

    // Unsigned ops must not fold in signed 64-bit arithmetic
    if ir_ex_kind(&m, u64_gt) != ir_ex_binary() { return 30; }
    if ir_ex_kind(&m, u8_add) != ir_ex_binary() { return 31; }
    if ir_ex_kind(&m, u8_neg) != ir_ex_unary() { return 32; }

    // Narrow signed ops: in-range folds, overflow does not diverge
    if ir_ex_kind(&m, i8_ok) != ir_ex_const() || ir_ex_a(&m, i8_ok) != 30 { return 40; }
    if ir_ex_kind(&m, i8_ovf) != ir_ex_binary() { return 41; }
    if ir_ex_kind(&m, i8_neg_ok) != ir_ex_const() || ir_ex_a(&m, i8_neg_ok) != -5 { return 42; }
    if ir_ex_kind(&m, i8_neg_ovf) != ir_ex_unary() { return 43; }

    ir_free(m);
    println_i64(777);
    return 0;
}
"#,
    )
    .expect("write opt_ir_unit.ichor");

    let build = Command::new(stage1)
        .current_dir(&root)
        .args(["build", "--backend=c", "--opt=2"])
        .arg(&unit_src)
        .args(["-o"])
        .arg(&unit_bin)
        .output_retry()
        .expect("stage1 build opt_ir_unit");
    assert!(
        build.status.success(),
        "stage1 failed building opt_ir_unit:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&unit_bin)
        .output_retry()
        .expect("run opt_ir_unit");
    assert!(
        run.status.success(),
        "opt_ir_unit failed with exit {:?}:\nstdout: {}\nstderr: {}",
        run.status.code(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "777");

    // 2. IEEE 754 NaN & Inf self-comparison runtime check at --opt=0 and --opt=2
    let float_src = dir.join("float_nan_inf.ichor");
    let float_o0 = dir.join("float_nan_inf_o0");
    let float_o2 = dir.join("float_nan_inf_o2");
    fs::write(
        &float_src,
        r#"
fn check_float(x: f64) -> i64 {
    let mut bits = 0;
    if x == x { bits = bits + 1; }
    if x != x { bits = bits + 2; }
    if x < x  { bits = bits + 4; }
    if x <= x { bits = bits + 8; }
    if x > x  { bits = bits + 16; }
    if x >= x { bits = bits + 32; }
    let d = x - x;
    if d == d { bits = bits + 64; }
    return bits;
}

fn main() -> i64 {
    let zero: f64 = 0.0;
    let one: f64 = 1.0;
    let nan: f64 = zero / zero;
    let inf: f64 = one / zero;
    // NaN: only != is true (bit 2), NaN - NaN is NaN so d==d is false -> 2
    println_i64(check_float(nan));
    // Inf: ==, <=, >= are true (1+8+32=41), Inf - Inf is NaN so d==d is false -> 41
    println_i64(check_float(inf));
    // Normal 1.0: ==, <=, >= are true (41), 1.0 - 1.0 == 0.0 so d==d is true (+64=105)
    println_i64(check_float(one));
    return 0;
}
"#,
    )
    .expect("write float_nan_inf.ichor");

    for (opt, out) in [("--opt=0", &float_o0), ("--opt=2", &float_o2)] {
        let b = Command::new(stage1)
            .args(["build", "--backend=c", opt])
            .arg(&float_src)
            .args(["-o"])
            .arg(out)
            .output_retry()
            .expect("stage1 build float_nan_inf");
        assert!(
            b.status.success(),
            "stage1 failed building float_nan_inf {}: {}",
            opt,
            String::from_utf8_lossy(&b.stderr)
        );
    }
    let f0 = Command::new(&float_o0).output_retry().expect("run float o0");
    let f2 = Command::new(&float_o2).output_retry().expect("run float o2");
    assert!(f0.status.success() && f2.status.success());
    assert_eq!(String::from_utf8_lossy(&f0.stdout), "2\n41\n105\n");
    assert_eq!(String::from_utf8_lossy(&f2.stdout), "2\n41\n105\n");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_selfhost_unsigned_ops_elf_and_wasm_parity() {
    let dir = fresh_temp_dir("selfhost_unsigned_ops");
    let stage1 = cached_stage1();
    let src = dir.join("unsigned_ops.ichor");

    fs::write(
        &src,
        r#"
static mut STATIC_U8: u8 = 200;

fn main() -> i64 {
    let mut fails: i64 = 0;

    // 1. u64 division, remainder, logical right shift, and ordered comparisons
    let hi: u64 = (0 - 1) as u64;
    let msb: u64 = (1 as u64) << 63;
    let one: u64 = 1 as u64;
    let two: u64 = 2 as u64;
    let three: u64 = 3 as u64;

    if (hi / two) as i64 != 9223372036854775807 { fails = fails + 1; }
    if (msb / two) as i64 != 4611686018427387904 { fails = fails + 2; }
    if (hi / 2) as i64 != 9223372036854775807 { fails = fails + 4; }
    if (hi % three) as i64 != 0 { fails = fails + 8; }
    if (msb % three) as i64 != 2 { fails = fails + 16; }

    let sh1: i64 = 1;
    let sh63: i64 = 63;
    if (hi >> sh1) as i64 != 9223372036854775807 { fails = fails + 32; }
    if (msb >> sh63) as i64 != 1 { fails = fails + 64; }

    if !(hi > one) { fails = fails + 128; }
    if !(one < hi) { fails = fails + 256; }
    if !(hi >= msb) { fails = fails + 512; }
    if !(msb <= hi) { fails = fails + 1024; }
    if hi < one { fails = fails + 2048; }
    if one > hi { fails = fails + 4096; }
    if !(hi > 1) { fails = fails + 8192; }
    if !(1 < hi) { fails = fails + 16384; }

    // 2. Local u64 and u8 compound >>= and /=
    let mut loc_u64: u64 = msb;
    loc_u64 >>= 1;
    if loc_u64 as i64 != 4611686018427387904 { fails = fails + 32768; }
    loc_u64 /= 2;
    if loc_u64 as i64 != 2305843009213693952 { fails = fails + 65536; }

    let mut loc_u8: u8 = 200 as u8;
    if (loc_u8 / (2 as u8)) as i64 != 100 { fails = fails + 131072; }
    if (loc_u8 % (7 as u8)) as i64 != 4 { fails = fails + 262144; }
    if (loc_u8 >> 1) as i64 != 100 { fails = fails + 524288; }
    if !(loc_u8 > (100 as u8)) { fails = fails + 1048576; }
    loc_u8 >>= 1;
    if loc_u8 as i64 != 100 { fails = fails + 2097152; }
    loc_u8 /= 2;
    if loc_u8 as i64 != 50 { fails = fails + 4194304; }

    // 3. *mut u8 compound >>= and /= and %=
    let mut b_shr: u8 = 200 as u8;
    let mut p_shr: *mut u8 = &mut b_shr as *mut u8;
    // SAFETY: p_shr points to live local b_shr within this function.
    unsafe {
        *p_shr >>= 1;
        if (*p_shr) as i64 != 100 { fails = fails + 8388608; }
    }

    let mut b_div: u8 = 200 as u8;
    let mut p_div: *mut u8 = &mut b_div as *mut u8;
    // SAFETY: p_div points to live local b_div within this function.
    unsafe {
        *p_div /= 2;
        if (*p_div) as i64 != 100 { fails = fails + 16777216; }
    }

    let mut b_rem: u8 = 250 as u8;
    let mut p_rem: *mut u8 = &mut b_rem as *mut u8;
    // SAFETY: p_rem points to live local b_rem within this function.
    unsafe {
        *p_rem %= 7;
        if (*p_rem) as i64 != 5 { fails = fails + 33554432; }
    }

    // 4. static mut u8 compound >>= and /=
    // SAFETY: Single-threaded test accessing module-local static mut.
    unsafe {
        STATIC_U8 >>= 1;
        if STATIC_U8 as i64 != 100 { fails = fails + 67108864; }
        STATIC_U8 /= 2;
        if STATIC_U8 as i64 != 50 { fails = fails + 134217728; }
    }

    // 5. Signed i64 and *mut i8 sanity checks (signed ops stay signed, including i64 >> u64)
    let neg8: i64 = -8;
    let neg7: i64 = -7;
    let neg1: i64 = -1;
    if neg8 / 2 != -4 { fails = fails + 268435456; }
    if neg7 % 3 != -1 { fails = fails + 536870912; }
    if (neg8 >> one) != -4 { fails = fails + 1073741824; }
    if !(neg1 < 1) { fails = fails + 2147483648; }
    if neg1 > 1 { fails = fails + 4294967296; }

    let mut s_val: i8 = -40 as i8;
    let mut ps: *mut i8 = &mut s_val as *mut i8;
    // SAFETY: ps points to live local s_val within this function.
    unsafe {
        *ps >>= 1;
        if (*ps) as i64 != -20 { fails = fails + 8589934592; }
        *ps /= 2;
        if (*ps) as i64 != -10 { fails = fails + 17179869184; }
    }

    println_i64(fails);
    return fails;
}
"#,
    )
    .expect("write unsigned_ops.ichor");

    for opt in ["--opt=0", "--opt=2"] {
        let tag = if opt == "--opt=0" { "o0" } else { "o2" };

        // 1. C backend
        let c_bin = dir.join(format!("unsigned_c_{tag}"));
        let cb = Command::new(stage1)
            .args(["build", "--backend=c", opt])
            .arg(&src)
            .args(["-o"])
            .arg(&c_bin)
            .output_retry()
            .expect("stage1 build C unsigned_ops");
        assert!(
            cb.status.success(),
            "Stage 1 C build ({opt}) failed:\n{}",
            String::from_utf8_lossy(&cb.stderr)
        );
        let crun = Command::new(&c_bin).output_retry().expect("run C unsigned_ops");
        assert!(
            crun.status.success(),
            "C run ({opt}) failed with {:?}, stdout={}, stderr={}",
            crun.status.code(),
            String::from_utf8_lossy(&crun.stdout),
            String::from_utf8_lossy(&crun.stderr)
        );
        let expected_stdout = String::from_utf8_lossy(&crun.stdout).to_string();
        assert_eq!(expected_stdout, "0\n", "C ({opt}) reported failures: {expected_stdout}");

        // 2. Native ELF64 backend
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            let elf_bin = dir.join(format!("unsigned_elf_{tag}"));
            let eb = Command::new(stage1)
                .args(["build", "--backend=native", opt])
                .arg(&src)
                .args(["-o"])
                .arg(&elf_bin)
                .output_retry()
                .expect("stage1 build ELF64 unsigned_ops");
            assert!(
                eb.status.success(),
                "Stage 1 ELF64 build ({opt}) failed:\n{}",
                String::from_utf8_lossy(&eb.stderr)
            );
            let erun = Command::new(&elf_bin).output_retry().expect("run ELF64 unsigned_ops");
            assert!(
                erun.status.success(),
                "ELF64 run ({opt}) failed with {:?}, stdout={}, stderr={}",
                erun.status.code(),
                String::from_utf8_lossy(&erun.stdout),
                String::from_utf8_lossy(&erun.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&erun.stdout),
                expected_stdout,
                "ELF64 ({opt}) output must match C reference"
            );
        }

        // 3. WebAssembly backend (--emit=wasm)
        let wasm_bin = dir.join(format!("unsigned_{tag}.wasm"));
        let wb = Command::new(stage1)
            .args(["build", "--emit=wasm", opt])
            .arg(&src)
            .args(["-o"])
            .arg(&wasm_bin)
            .output_retry()
            .expect("stage1 build Wasm unsigned_ops");
        assert!(
            wb.status.success(),
            "Stage 1 Wasm build ({opt}) failed:\n{}",
            String::from_utf8_lossy(&wb.stderr)
        );
        let wbytes = fs::read(&wasm_bin).expect("read unsigned wasm");
        assert!(wbytes.starts_with(b"\0asm\x01\0\0\0"), "invalid wasm header");

        if let Ok(node_check) = Command::new("node").arg("--version").output() {
            if node_check.status.success() {
                let wasm_path_js = serde_json_escape(&wasm_bin.display().to_string());
                let wasi_script = format!(
                    r#"const fs=require('fs');
const b=fs.readFileSync({wasm_path_js});
if(!WebAssembly.validate(b))process.exit(2);
(async()=>{{
  let WASI=null;
  try{{({{WASI}}=require('node:wasi'));}}catch{{}}
  if(WASI){{
    const wasi=new WASI({{version:'preview1',returnOnExit:true}});
    const imports=typeof wasi.getImportObject==='function'?wasi.getImportObject():{{wasi_snapshot_preview1:wasi.wasiImport}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    wasi.start(instance);
  }}else{{
    let mem=null;
    const imports={{wasi_snapshot_preview1:{{fd_write:(fd,iovs,iovs_len,nwritten)=>{{
      const dv=new DataView(mem.buffer);
      let total=0;
      for(let i=0;i<iovs_len;i++){{
        const ptr=dv.getUint32(iovs+i*8,true);
        const len=dv.getUint32(iovs+i*8+4,true);
        const bytes=new Uint8Array(mem.buffer,ptr,len);
        if(fd===1)fs.writeSync(1,bytes);
        else if(fd===2)fs.writeSync(2,bytes);
        total+=len;
      }}
      dv.setUint32(nwritten,total,true);
      return 0;
    }}}}}};
    const {{instance}}=await WebAssembly.instantiate(b,imports);
    mem=instance.exports.memory;
    if(!mem||typeof instance.exports._start!=='function')process.exit(3);
    instance.exports._start();
  }}
}})().catch(e=>{{console.error(e);process.exit(4);}});"#
                );
                let mut wrun = Command::new("node")
                    .args(["-e", &wasi_script])
                    .output()
                    .expect("run unsigned Wasm under WASI");
                if !wrun.status.success() {
                    if let Ok(retry) = Command::new("node")
                        .args(["--experimental-wasi-unstable-preview1", "-e", &wasi_script])
                        .output()
                    {
                        wrun = retry;
                    }
                }
                assert!(
                    wrun.status.success(),
                    "Wasm ({opt}) WASI run failed ({:?}):\nstdout={}\nstderr={}",
                    wrun.status.code(),
                    String::from_utf8_lossy(&wrun.stdout),
                    String::from_utf8_lossy(&wrun.stderr)
                );
                assert_eq!(
                    String::from_utf8_lossy(&wrun.stdout),
                    expected_stdout,
                    "Wasm ({opt}) output must match C reference"
                );
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}



