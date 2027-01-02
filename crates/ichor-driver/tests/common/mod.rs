#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use ichor_driver::{
    compile_file, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt,
};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);
static ICHOR_BIN: OnceLock<PathBuf> = OnceLock::new();

pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

pub fn fresh_dir(label: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_test_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

pub fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_bin_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ))
}

pub fn temp_path(prefix: &str, ext: &str) -> PathBuf {
    let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let name = if ext.is_empty() {
        format!("ichor_tmp_{}_{}_{}", prefix, pid, id)
    } else {
        format!("ichor_tmp_{}_{}_{}.{}", prefix, pid, id, ext)
    };
    std::env::temp_dir().join(name)
}

pub fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

/// Resolves the `ichor` CLI binary path once per test binary using `CARGO_BIN_EXE_ichor`,
/// `CARGO_TARGET_DIR`, or the active test executable's target profile directory, and builds
/// `ichor-cli` into that active target directory if it is not yet present.
pub fn ichor_bin() -> &'static Path {
    ICHOR_BIN
        .get_or_init(|| {
            if let Some(exe) = std::env::var_os("CARGO_BIN_EXE_ichor") {
                let p = PathBuf::from(exe);
                if p.is_file() {
                    return p;
                }
            }

            let bin_name = format!("ichor{}", std::env::consts::EXE_SUFFIX);
            let root = workspace_root();

            let current_profile_dir = std::env::current_exe().ok().and_then(|exe| {
                exe.ancestors().skip(1).find_map(|anc| {
                    let name = anc.file_name()?.to_str()?;
                    if name == "debug" || name == "release" {
                        Some(anc.to_path_buf())
                    } else {
                        None
                    }
                })
            });

            let is_release = current_profile_dir
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                == Some("release");
            let profile_name = if is_release { "release" } else { "debug" };

            // Fast path: binary already exists alongside the active test binary's profile dir.
            if let Some(ref profile_dir) = current_profile_dir {
                let candidate = profile_dir.join(&bin_name);
                if candidate.is_file() {
                    return candidate;
                }
            }

            // Determine the active target directory from CARGO_TARGET_DIR or the test executable.
            let target_dir = if let Some(env_dir) = std::env::var_os("CARGO_TARGET_DIR") {
                let p = PathBuf::from(env_dir);
                if p.is_absolute() {
                    p
                } else if let Some(ref profile_dir) = current_profile_dir {
                    profile_dir
                        .parent()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| root.join(&p))
                } else {
                    root.join(&p)
                }
            } else if let Some(ref profile_dir) = current_profile_dir {
                profile_dir
                    .parent()
                    .map(Path::to_path_buf)
                    .expect("active cargo target directory")
            } else {
                panic!("unable to determine active cargo target directory for ichor binary");
            };

            let target_candidate = target_dir.join(profile_name).join(&bin_name);
            if target_candidate.is_file() {
                return target_candidate;
            }

            let mut cmd = Command::new("cargo");
            cmd.args(["build", "-p", "ichor-cli", "--bin", "ichor"])
                .arg("--target-dir")
                .arg(&target_dir)
                .env_remove("RUSTFLAGS")
                .env_remove("CARGO_ENCODED_RUSTFLAGS")
                .env_remove("CARGO_BUILD_RUSTFLAGS")
                .current_dir(&root);
            if is_release {
                cmd.arg("--release");
            }
            let status = cmd.status().expect("build ichor-cli binary");
            assert!(status.success(), "cargo build -p ichor-cli --bin ichor failed");
            assert!(
                target_candidate.is_file(),
                "expected built ichor binary at {}",
                target_candidate.display()
            );
            target_candidate
        })
        .as_path()
}

pub fn run_ichor(cwd: &Path, args: &[&str]) -> Output {
    Command::new(ichor_bin())
        .current_dir(cwd)
        .args(args)
        .output_retry()
        .expect("execute ichor")
}

pub fn execute_compiled_binary(bin: &Path) -> Output {
    Command::new(bin)
        .output_retry()
        .unwrap_or_else(|err| panic!("failed to execute compiled binary {}: {:?}", bin.display(), err))
}

pub fn compile_and_run_output(source: &str, backend: Backend, opt_level: u8) -> Output {
    let bin = temp_bin_path(&format!("{:?}_o{}", backend, opt_level));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    if let Err(diags) = compile_source(source, &opts) {
        panic!(
            "compilation failed ({:?} -O{}):\n{}",
            backend,
            opt_level,
            render_diagnostics("test.ichor", source, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = fs::remove_file(&bin);
    output
}

pub fn compile_and_run(source: &str, backend: Backend, opt_level: u8) -> (i32, String) {
    let output = compile_and_run_output(source, backend, opt_level);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if code != 0 {
        eprintln!(
            "binary ({:?}) exited {} (status: {:?}):\nstdout: {}\nstderr: {}",
            backend, code, output.status, stdout, stderr
        );
    }
    (code, stdout)
}

pub fn compile_file_and_run(path: &Path, backend: Backend, opt_level: u8) -> (i32, String) {
    let bin = temp_bin_path("file");
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    if let Err(diags) = compile_file(path, &opts) {
        let src = fs::read_to_string(path).unwrap_or_default();
        panic!(
            "compilation failed for {} ({:?}):\n{}",
            path.display(),
            backend,
            render_diagnostics(&path.display().to_string(), &src, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if code != 0 {
        eprintln!(
            "file binary ({:?}) exited {} (status: {:?}):\nstdout: {}\nstderr: {}",
            backend, code, output.status, stdout, stderr
        );
    }
    (code, stdout)
}

pub fn is_ci() -> bool {
    matches!(
        std::env::var("CI").ok().as_deref(),
        Some(v) if !v.is_empty() && !v.eq_ignore_ascii_case("false") && v != "0"
    )
}

/// Ensures an external test tool is available.
/// Panics when `CI` is set; prints an explicit diagnostic message to stderr and returns `false`
/// when running locally outside CI.
pub fn require_external_tool(tool: &str, available: bool, detail: &str) -> bool {
    if available {
        return true;
    }
    if is_ci() {
        panic!(
            "required external test tool `{}` is missing in CI ({})",
            tool, detail
        );
    }
    eprintln!(
        "skipping test outside CI: required external tool `{}` is unavailable ({})",
        tool, detail
    );
    false
}
