use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    compile_file, render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt,
};

static ECO_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn run_ichor_file(rel_path: &str, opt_level: u8) -> (i32, String, String) {
    let path = workspace_root().join(rel_path);
    assert!(path.is_file(), "missing ecosystem file: {}", path.display());

    let id = ECO_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let bin = std::env::temp_dir().join(format!(
        "ichor_eco_test_{}_{}",
        std::process::id(),
        id
    ));

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..CompileOptions::default()
    };

    if let Err(diags) = compile_file(&path, &opts) {
        let src = std::fs::read_to_string(&path).unwrap_or_default();
        panic!(
            "failed to compile `{}`:\n{}",
            rel_path,
            render_diagnostics(rel_path, &src, &diags)
        );
    }

    let output = Command::new(&bin)
        .output_retry()
        .expect("failed to execute compiled ecosystem test binary");
    let _ = std::fs::remove_file(&bin);

    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    (code, stdout, stderr)
}

#[test]
fn test_ecosystem_encoding_json_and_protobuf() {
    let (code, stdout, stderr) = run_ichor_file("std/encoding/encoding_test.ichor", 2);
    assert_eq!(
        code, 0,
        "encoding_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_sqlite_memory_db_and_transactions() {
    let (code, stdout, stderr) = run_ichor_file("std/db/sqlite_test.ichor", 2);
    assert_eq!(
        code, 0,
        "sqlite_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_gpu_ui_headless_pipeline() {
    let (code, stdout, stderr) = run_ichor_file("std/ui/gpu_test.ichor", 2);
    assert_eq!(
        code, 0,
        "gpu_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_http_loopback_client_server() {
    let (code, stdout, stderr) = run_ichor_file("std/net/http_test.ichor", 2);
    assert_eq!(
        code, 0,
        "http_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_grpc_unary_and_streaming() {
    let (code, stdout, stderr) = run_ichor_file("std/net/grpc_test.ichor", 2);
    assert_eq!(
        code, 0,
        "grpc_test.ichor failed (code={}, stdout={}, stderr={})",
        code, stdout, stderr
    );
    assert_eq!(stdout.trim(), "0");
}

#[test]
fn test_ecosystem_examples_run_cleanly() {
    let (code, stdout, stderr) = run_ichor_file("examples/ecosystem/sqlite_demo.ichor", 2);
    assert_eq!(code, 0, "sqlite_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "150");

    let (code, stdout, stderr) =
        run_ichor_file("examples/ecosystem/http_server_client_demo.ichor", 2);
    assert_eq!(code, 0, "http_server_client_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "200");

    let (code, stdout, stderr) = run_ichor_file("examples/ecosystem/grpc_demo.ichor", 2);
    assert_eq!(code, 0, "grpc_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "42");

    let (code, stdout, stderr) = run_ichor_file("examples/ecosystem/gpu_ui_demo.ichor", 2);
    assert_eq!(code, 0, "gpu_ui_demo failed: {}", stderr);
    assert_eq!(stdout.trim(), "0");
    assert!(
        Path::new("/tmp/ichor_gpu_ui_demo.ppm").is_file(),
        "expected gpu_ui_demo.ichor to export /tmp/ichor_gpu_ui_demo.ppm"
    );
}
