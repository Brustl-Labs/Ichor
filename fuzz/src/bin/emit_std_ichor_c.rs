//! Emits C11 source for `fuzz/src/ichor_std_fuzz_dispatch.ichor` using `ichor-driver`.
//!
//! Invoked by `fuzz/scripts/build_fuzz.sh` so the compiled `.ichor` standard library
//! bytecode dispatcher can be compiled with sanitizer coverage (`libFuzzer`, `AFL++`,
//! or C-ABI `replay`) and linked directly into the fuzzer binary.

use std::path::{Path, PathBuf};

use ichor_driver::{compile_file, render_diagnostics, Backend, CompileOptions, EmitKind};

fn main() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .expect("fuzz/Cargo.toml should live directly under repository root");

    let mut input = manifest_dir.join("src/ichor_std_fuzz_dispatch.ichor");
    let mut output: Option<PathBuf> = None;

    for arg in std::env::args().skip(1) {
        if let Some(p) = arg.strip_prefix("--input=") {
            input = PathBuf::from(p);
        } else if let Some(p) = arg.strip_prefix("--output=") {
            output = Some(PathBuf::from(p));
        } else {
            eprintln!("usage: emit-std-ichor-c [--input=<path>] [--output=<path>]");
            std::process::exit(2);
        }
    }

    let std_dir = repo_root.join("std");
    std::env::set_var("ICHOR_STD_PATH", &std_dir);

    let opts = CompileOptions {
        backend: Backend::C,
        opt_level: 1,
        emit: EmitKind::C,
        output_path: None,
        cache_dir: None,
        ..CompileOptions::default()
    };

    let res = compile_file(&input, &opts).unwrap_or_else(|diags| {
        let src = std::fs::read_to_string(&input).unwrap_or_default();
        eprintln!(
            "failed to emit C for `{}`:\n{}",
            input.display(),
            render_diagnostics(&input.display().to_string(), &src, &diags)
        );
        std::process::exit(1);
    });

    let c_code = res.emitted_text.expect("EmitKind::C must produce C source");
    match output {
        Some(out_path) => {
            if let Some(parent) = out_path.parent() {
                if !parent.as_os_str().is_empty() && parent != Path::new("") {
                    std::fs::create_dir_all(parent).expect("create output directory");
                }
            }
            std::fs::write(&out_path, c_code).expect("write emitted C source");
        }
        None => {
            print!("{}", c_code);
        }
    }
}
