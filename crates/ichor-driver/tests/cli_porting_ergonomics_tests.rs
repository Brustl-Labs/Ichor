use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static CLI_TEST_ID: AtomicUsize = AtomicUsize::new(0);

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn ichor_bin() -> PathBuf {
    let root = repo_root();
    let release = root.join("target/release/ichor");
    if release.is_file() {
        return release;
    }
    let debug = root.join("target/debug/ichor");
    if debug.is_file() {
        return debug;
    }
    let status = Command::new("cargo")
        .args(["build", "-p", "ichor-cli"])
        .current_dir(&root)
        .status()
        .expect("build ichor-cli");
    assert!(status.success(), "cargo build -p ichor-cli failed");
    debug
}

#[test]
fn cli_check_json_and_message_format_aliases_work_on_manifest_project() {
    let root = repo_root();
    let bin = ichor_bin();
    let project = root.join("examples/log_metrics");

    for flag in ["--json", "--message-format=json"] {
        let out = Command::new(&bin)
            .args(["check", project.to_str().unwrap(), flag])
            .output()
            .expect("run ichor check");
        assert!(
            out.status.success(),
            "ichor check {} failed: {}",
            flag,
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("\"ok\": true"),
            "expected JSON ok=true for {}, got: {}",
            flag,
            stdout
        );
    }
}

#[test]
fn cli_doc_generates_markdown_and_json_for_log_metrics() {
    let root = repo_root();
    let bin = ichor_bin();
    let project = root.join("examples/log_metrics");

    let id = CLI_TEST_ID.fetch_add(1, Ordering::Relaxed);
    let doc_dir = std::env::temp_dir().join(format!("ichor_cli_doc_{}_{}", std::process::id(), id));

    let out = Command::new(&bin)
        .args([
            "doc",
            project.to_str().unwrap(),
            "--out",
            doc_dir.to_str().unwrap(),
        ])
        .output()
        .expect("run ichor doc");
    assert!(
        out.status.success(),
        "ichor doc failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let md = std::fs::read_to_string(doc_dir.join("index.md")).expect("read generated index.md");
    assert!(md.contains("# Ichor API Documentation"), "missing header");
    assert!(md.contains("parse_log_line"), "missing parser symbol");
    assert!(md.contains("ServiceSummary"), "missing aggregator symbol");

    let json_out = Command::new(&bin)
        .args(["doc", project.to_str().unwrap(), "--json"])
        .output()
        .expect("run ichor doc --json");
    assert!(json_out.status.success());
    let json_str = String::from_utf8_lossy(&json_out.stdout);
    assert!(json_str.contains("\"modules\""), "expected JSON modules");

    let _ = std::fs::remove_dir_all(&doc_dir);
}

#[test]
fn cli_bench_runs_and_emits_json_report() {
    let root = repo_root();
    let bin = ichor_bin();
    let project = root.join("examples/log_metrics");

    let out = Command::new(&bin)
        .args([
            "bench",
            project.to_str().unwrap(),
            "--dev",
            "--iterations",
            "2",
            "--warmup",
            "1",
            "--json",
        ])
        .output()
        .expect("run ichor bench");
    assert!(
        out.status.success(),
        "ichor bench failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"compile_ms\":"), "missing compile_ms: {}", stdout);
    assert!(stdout.contains("\"runtime_ms\":"), "missing runtime_ms: {}", stdout);
    assert!(stdout.contains("\"iterations\":2"), "missing iterations: {}", stdout);
}

#[test]
fn cli_test_and_run_pass_on_log_metrics_showcase() {
    let root = repo_root();
    let bin = ichor_bin();
    let project = root.join("examples/log_metrics");

    let run_out = Command::new(&bin)
        .args(["run", project.to_str().unwrap()])
        .output()
        .expect("run ichor run examples/log_metrics");
    assert!(
        run_out.status.success(),
        "ichor run examples/log_metrics failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let run_stdout = String::from_utf8_lossy(&run_out.stdout);
    assert!(
        run_stdout.contains("processed=8 parse_errors=1 distinct_statuses=5"),
        "unexpected showcase output: {}",
        run_stdout
    );

    let test_out = Command::new(&bin)
        .args(["test", project.to_str().unwrap()])
        .output()
        .expect("run ichor test examples/log_metrics");
    assert!(
        test_out.status.success(),
        "ichor test examples/log_metrics failed: {}",
        String::from_utf8_lossy(&test_out.stderr)
    );
    let test_stdout = String::from_utf8_lossy(&test_out.stdout);
    assert!(
        test_stdout.contains("4 passed; 0 failed"),
        "expected 4 passed tests: {}",
        test_stdout
    );
}
