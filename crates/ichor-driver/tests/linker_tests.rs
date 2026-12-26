use std::path::PathBuf;
use std::process::Command;

use ichor_driver::{
    compile_file, compile_source, discover_linker_with_lookup, Backend, CompileOptions, EmitKind,
    ExecCommandExt, LinkerKind, TargetPlatform, LINKER_ENV_VAR,
};

fn unique_tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ichor_linker_test_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn simple_program() -> &'static str {
    r#"
fn add(a: i64, b: i64) -> i64 {
    return a + b;
}

fn main() -> i32 {
    let sum = add(19, 23);
    print_i64(sum);
    return 0;
}
"#
}

#[test]
fn linker_discovery_priority_combinations_linux() {
    let lookup = |bins: &'static [&'static str]| {
        move |name: &str| {
            if bins.contains(&name) {
                Some(PathBuf::from(format!("/usr/bin/{}", name)))
            } else {
                None
            }
        }
    };

    // 1. All present -> mold
    let r = discover_linker_with_lookup(
        TargetPlatform::Linux,
        None,
        lookup(&["mold", "ld.lld", "lld", "ld.gold", "ld.bfd"]),
        |_| false,
    )
    .unwrap();
    assert_eq!(r.kind, LinkerKind::Mold);

    // 2. mold absent -> lld
    let r = discover_linker_with_lookup(
        TargetPlatform::Linux,
        None,
        lookup(&["ld.lld", "ld.gold", "ld.bfd"]),
        |_| false,
    )
    .unwrap();
    assert_eq!(r.kind, LinkerKind::Lld);

    // 3. mold + lld absent -> ld.gold
    let r = discover_linker_with_lookup(
        TargetPlatform::Linux,
        None,
        lookup(&["ld.gold", "ld.bfd"]),
        |_| false,
    )
    .unwrap();
    assert_eq!(r.kind, LinkerKind::Gold);

    // 4. Only ld.bfd -> ld.bfd with single-line warning
    let r = discover_linker_with_lookup(
        TargetPlatform::Linux,
        None,
        lookup(&["ld.bfd"]),
        |_| false,
    )
    .unwrap();
    assert_eq!(r.kind, LinkerKind::Bfd);
    assert!(r.fallback_warning.is_some());
}

#[test]
fn compile_and_run_with_explicit_linkers_and_timings_across_backends() {
    let dir = unique_tmp_dir("backends");
    let src = simple_program();

    for (backend, name) in [
        (Backend::Cranelift, "cranelift"),
        (Backend::C, "c"),
        (Backend::Llvm, "llvm"),
    ] {
        let out_bin = dir.join(format!("app_{}", name));
        let opts = CompileOptions {
            backend,
            opt_level: if backend == Backend::Cranelift { 0 } else { 2 },
            emit: EmitKind::Binary,
            output_path: Some(out_bin.clone()),
            linker: Some("ld.bfd".to_string()),
            ..CompileOptions::default()
        };

        let res = compile_source(src, &opts).expect("compile_source should succeed with ld.bfd");
        assert_eq!(res.timings.linker_used.as_deref(), Some("ld.bfd"));
        let summary = res.timings.format_summary();
        assert!(
            summary.contains("link=") && summary.contains("(linker=ld.bfd)"),
            "expected link phase and linker name in timings summary, got: {}",
            summary
        );

        let run = Command::new(&out_bin)
            .output_retry()
            .expect("execute binary");
        assert!(run.status.success(), "binary failed for backend {}", name);
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42");
    }

    // Also test explicit absolute path to /usr/bin/ld.bfd if present on Linux
    let abs_bfd = PathBuf::from("/usr/bin/ld.bfd");
    if abs_bfd.is_file() {
        let out_bin = dir.join("app_abs_bfd");
        let opts = CompileOptions {
            backend: Backend::Cranelift,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(out_bin.clone()),
            linker: Some(abs_bfd.display().to_string()),
            ..CompileOptions::default()
        };
        let res = compile_source(src, &opts).expect("compile with absolute ld.bfd path");
        assert_eq!(res.timings.linker_used.as_deref(), Some("ld.bfd"));
        let run = Command::new(&out_bin)
            .output_retry()
            .expect("execute binary");
        assert!(run.status.success());
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn invalid_linker_override_fails_with_e0436() {
    let dir = unique_tmp_dir("invalid_override");
    let out_bin = dir.join("should_not_exist");

    let opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        linker: Some("/nonexistent/ichor/custom-ld".to_string()),
        ..CompileOptions::default()
    };

    let diags = compile_source(simple_program(), &opts).unwrap_err();
    assert_eq!(diags[0].code, "E0436");
    assert!(
        diags[0].message.contains("/nonexistent/ichor/custom-ld"),
        "unexpected error message: {}",
        diags[0].message
    );
    assert!(!out_bin.exists());

    // Even when Backend::Native is selected, an invalid explicit linker must fail cleanly
    let opts_native = CompileOptions {
        backend: Backend::Native,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        linker: Some("/nonexistent/ichor/native-ld".to_string()),
        ..CompileOptions::default()
    };
    let diags_native = compile_source(simple_program(), &opts_native).unwrap_err();
    assert_eq!(diags_native[0].code, "E0436");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_build_linker_override_is_honored() {
    let dir = unique_tmp_dir("manifest_linker");
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    std::fs::write(
        dir.join("ichor.toml"),
        r#"[package]
name = "linker_cfg_demo"
version = "0.1.0"
entry = "src/main.ichor"

[build]
linker = "ld.bfd"
"#,
    )
    .unwrap();

    let main_ichor = src_dir.join("main.ichor");
    std::fs::write(&main_ichor, simple_program()).unwrap();
    let out_bin = dir.join("demo_bin");

    let opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        ..CompileOptions::default()
    };

    let res = compile_file(&main_ichor, &opts).expect("compile with manifest [build].linker");
    assert_eq!(res.timings.linker_used.as_deref(), Some("ld.bfd"));

    let run = Command::new(&out_bin)
        .output_retry()
        .expect("run binary");
    assert!(run.status.success());
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_linker_and_env_override_behavior() {
    // Locate the workspace ichor binary if already built, or build it via cargo test target dir.
    let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let status = Command::new("cargo")
        .args(["build", "-p", "ichor-cli"])
        .current_dir(&workspace_root)
        .status()
        .expect("build ichor-cli");
    assert!(status.success(), "cargo build -p ichor-cli failed");

    let ichor_bin = workspace_root.join("target/debug/ichor");
    assert!(ichor_bin.is_file(), "expected ichor binary at {:?}", ichor_bin);

    let dir = unique_tmp_dir("cli_linker");
    let main_ichor = dir.join("main.ichor");
    std::fs::write(&main_ichor, simple_program()).unwrap();
    let out_bin = dir.join("out_bin");

    // 1. Invalid --linker path returns non-zero exit code and clear message
    let bad_cli = Command::new(&ichor_bin)
        .args([
            "build",
            main_ichor.to_str().unwrap(),
            "--backend=cranelift",
            "--opt=0",
            "--linker=/no/such/linker/binary",
            "-o",
            out_bin.to_str().unwrap(),
        ])
        .output_retry()
        .expect("run ichor with bad --linker");
    assert!(!bad_cli.status.success(), "bad --linker must fail");
    let stderr = String::from_utf8_lossy(&bad_cli.stderr);
    assert!(
        stderr.contains("E0436") && stderr.contains("/no/such/linker/binary"),
        "expected clear E0436 error message, got: {}",
        stderr
    );

    // 2. Invalid ICHOR_LINKER env var returns non-zero exit code and clear message
    let bad_env = Command::new(&ichor_bin)
        .env(LINKER_ENV_VAR, "/no/such/env/linker")
        .args([
            "build",
            main_ichor.to_str().unwrap(),
            "--backend=cranelift",
            "--opt=0",
            "-o",
            out_bin.to_str().unwrap(),
        ])
        .output_retry()
        .expect("run ichor with bad ICHOR_LINKER");
    assert!(!bad_env.status.success(), "bad ICHOR_LINKER must fail");
    let stderr_env = String::from_utf8_lossy(&bad_env.stderr);
    assert!(
        stderr_env.contains("E0436") && stderr_env.contains("/no/such/env/linker"),
        "expected clear E0436 error for ICHOR_LINKER, got: {}",
        stderr_env
    );

    // 3. Valid ICHOR_LINKER=ld.bfd + --timings reports separate link phase & linker=ld.bfd
    let ok_env = Command::new(&ichor_bin)
        .env(LINKER_ENV_VAR, "ld.bfd")
        .args([
            "build",
            main_ichor.to_str().unwrap(),
            "--backend=cranelift",
            "--opt=0",
            "--timings",
            "-o",
            out_bin.to_str().unwrap(),
        ])
        .output_retry()
        .expect("run ichor with ICHOR_LINKER=ld.bfd");
    assert!(
        ok_env.status.success(),
        "expected success with ICHOR_LINKER=ld.bfd, stderr: {}",
        String::from_utf8_lossy(&ok_env.stderr)
    );
    let timings_stderr = String::from_utf8_lossy(&ok_env.stderr);
    assert!(
        timings_stderr.contains("link=") && timings_stderr.contains("(linker=ld.bfd)"),
        "expected link timing & linker=ld.bfd in stderr, got: {}",
        timings_stderr
    );

    // 4. CLI --linker overrides ICHOR_LINKER (when ld.gold is available)
    if PathBuf::from("/usr/bin/ld.gold").is_file() {
        let override_cli = Command::new(&ichor_bin)
            .env(LINKER_ENV_VAR, "ld.bfd")
            .args([
                "build",
                main_ichor.to_str().unwrap(),
                "--backend=cranelift",
                "--opt=0",
                "--linker=ld.gold",
                "--timings",
                "-o",
                out_bin.to_str().unwrap(),
            ])
            .output_retry()
            .expect("run ichor with --linker=ld.gold overriding ICHOR_LINKER");
        assert!(
            override_cli.status.success(),
            "expected success with --linker=ld.gold, stderr: {}",
            String::from_utf8_lossy(&override_cli.stderr)
        );
        let override_stderr = String::from_utf8_lossy(&override_cli.stderr);
        assert!(
            override_stderr.contains("(linker=ld.gold)"),
            "expected CLI --linker=ld.gold to override ICHOR_LINKER=ld.bfd, got: {}",
            override_stderr
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
