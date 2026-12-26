use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{compile_file, render_diagnostics, Backend, CompileOptions, EmitKind};

static BOOTSTRAP_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let id = BOOTSTRAP_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_selfhost_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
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
    mem_rt_free(arg1_buf);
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
    mem_rt_free(env_buf);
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
        .output()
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
        .output()
        .expect("run stage1 version");
    assert!(v1.status.success());
    assert!(String::from_utf8_lossy(&v1.stdout).contains("ichorc"));

    // Stage 1 -> Stage 2 (self-compilation)
    let s1_build = Command::new(&stage1)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--opt=1", "-o"])
        .arg(&stage2)
        .output()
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
        .output()
        .expect("stage1 emit-c");
    assert!(s1_emit.status.success());

    let s2_emit = Command::new(&stage2)
        .current_dir(&root)
        .args(["build", "compiler/main.ichor", "--emit=c", "-o"])
        .arg(&stage2_c)
        .output()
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
            .output()
            .expect("stage2 build example");
        assert!(
            b.status.success(),
            "Stage 2 failed to compile {}:\n{}",
            example,
            String::from_utf8_lossy(&b.stderr)
        );
        let r = Command::new(&bin).output().expect("run stage2 example");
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
        .output()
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
        .output()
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
