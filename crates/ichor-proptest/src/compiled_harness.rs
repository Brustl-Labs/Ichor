//! Compiled `.ichor` differential property-testing harness with ASan + UBSan.
//!
//! Compiles each `.ichor` container driver binary **once** per test suite using
//! `Backend::C` and `SanitizerMode::AddressAndUndefined`, then streams randomized
//! integer command sequences over stdin and parses integer results from stdout.
//!
//! Every execution runs with `ASAN_OPTIONS=detect_leaks=1:abort_on_error=1` and
//! `UBSAN_OPTIONS=print_stacktrace=1:halt_on_error=1`, catching heap overflows,
//! use-after-free, leaks, and undefined behavior on every generated and shrunk case.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
    SanitizerMode,
};

static DRIVER_BUILD_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Resolves the workspace root containing `std/`.
pub fn workspace_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("ichor-proptest manifest should live under <workspace>/crates/ichor-proptest")
        .to_path_buf()
}

/// Reusable `.ichor` integer-stdin reader snippet (uses standard C `getchar()`).
///
/// Protocol: whitespace-separated signed 64-bit decimal integers terminated by EOF.
/// `read_i64()` sets the caller's sentinel or returns a `ReadI64Result { ok, val }`.
pub const ICHOR_STDIN_READER: &str = r#"
// SAFETY: Standard C libc `getchar()` reads the next byte or EOF from stdin.
extern "C" fn getchar() -> i32;

struct ReadI64 {
    ok: bool,
    val: i64,
}

fn read_next_i64() -> ReadI64 {
    // SAFETY: `getchar()` is a standard C library call with no pointer arguments.
    let mut c = unsafe { getchar() };
    while c == 32 || c == 10 || c == 13 || c == 9 {
        // SAFETY: `getchar()` is a standard C library call with no pointer arguments.
        c = unsafe { getchar() };
    }
    if c < 0 {
        return ReadI64 { ok: false, val: 0 };
    }
    let mut neg = false;
    if c == 45 {
        neg = true;
        // SAFETY: `getchar()` is a standard C library call with no pointer arguments.
        c = unsafe { getchar() };
    }
    let mut acc: i64 = 0;
    let mut has_digit = false;
    while c >= 48 && c <= 57 {
        has_digit = true;
        acc = acc * 10 + ((c - 48) as i64);
        // SAFETY: `getchar()` is a standard C library call with no pointer arguments.
        c = unsafe { getchar() };
    }
    if !has_digit {
        return ReadI64 { ok: false, val: 0 };
    }
    if neg {
        acc = 0 - acc;
    }
    return ReadI64 { ok: true, val: acc };
}
"#;

/// A compiled `.ichor` driver binary instrumented with ASan + UBSan.
pub struct CompiledIchorDriver {
    name: String,
    binary_path: PathBuf,
    _source_path: PathBuf,
}

impl CompiledIchorDriver {
    /// Compiles `source` (which may `import std::...`) once under `Backend::C`
    /// with `SanitizerMode::AddressAndUndefined`.
    pub fn compile(name: &str, source: &str) -> Self {
        let root = workspace_root();
        let std_dir = root.join("std");
        assert!(
            std_dir.is_dir(),
            "missing std/ directory at {}",
            std_dir.display()
        );
        std::env::set_var("ICHOR_STD_PATH", &std_dir);

        let id = DRIVER_BUILD_COUNTER.fetch_add(1, Ordering::Relaxed);
        let work_dir = std::env::temp_dir().join(format!(
            "ichor_proptest_drv_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        std::fs::create_dir_all(&work_dir).expect("create proptest driver temp dir");

        let source_path = work_dir.join(format!("{}.ichor", name));
        let binary_path = work_dir.join(name);
        std::fs::write(&source_path, source).expect("write .ichor driver source");

        let opts = CompileOptions {
            backend: Backend::C,
            opt_level: 1,
            emit: EmitKind::Binary,
            output_path: Some(binary_path.clone()),
            cache_dir: None,
            sanitizer: SanitizerMode::AddressAndUndefined,
            ..CompileOptions::default()
        };

        let compiled = match compile_file(&source_path, &opts) {
            Ok(res) => res,
            Err(diags) => {
                panic!(
                    "failed to compile `.ichor` property driver `{}` under ASan+UBSan:\n{}",
                    name,
                    render_diagnostics(&source_path.display().to_string(), source, &diags)
                );
            }
        };
        assert_eq!(
            compiled.backend_used,
            Some(Backend::C),
            "compiled property driver `{}` must use Backend::C under ASan+UBSan",
            name
        );

        Self {
            name: name.to_string(),
            binary_path,
            _source_path: source_path,
        }
    }

    /// Streams `stdin_script` to the compiled ASan+UBSan binary and parses every
    /// non-empty stdout line as an `i64`.
    pub fn run_i64_stream(&self, stdin_script: &str) -> Result<Vec<i64>, String> {
        let mut child = Command::new(&self.binary_path)
            .env("ASAN_OPTIONS", "detect_leaks=1:abort_on_error=1:symbolize=1")
            .env("UBSAN_OPTIONS", "print_stacktrace=1:halt_on_error=1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_retry()
            .map_err(|e| format!("failed to spawn compiled driver `{}`: {}", self.name, e))?;

        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(stdin_script.as_bytes())
                .map_err(|e| format!("failed writing stdin to `{}`: {}", self.name, e))?;
        }

        let output = child
            .wait_with_output()
            .map_err(|e| format!("failed waiting on `{}`: {}", self.name, e))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        if stderr.contains("AddressSanitizer")
            || stderr.contains("LeakSanitizer")
            || stderr.contains("runtime error:")
        {
            return Err(format!(
                "ASan/UBSan detected error in compiled `{}`:\n{}",
                self.name, stderr
            ));
        }

        if !output.status.success() {
            return Err(format!(
                "compiled `{}` exited with status {:?}\nstdout:\n{}\nstderr:\n{}",
                self.name,
                output.status.code(),
                stdout,
                stderr
            ));
        }

        let mut values = Vec::new();
        for (idx, line) in stdout.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parsed = trimmed.parse::<i64>().map_err(|e| {
                format!(
                    "compiled `{}` emitted non-i64 on line {}: `{}` ({})",
                    self.name,
                    idx + 1,
                    trimmed,
                    e
                )
            })?;
            values.push(parsed);
        }
        Ok(values)
    }
}
