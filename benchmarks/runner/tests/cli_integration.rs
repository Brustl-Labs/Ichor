use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use ichor_bench_runner::json::parse_json;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "ichor_bench_itest_{}_{}_{}",
            name,
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_executable(path: &Path, content: &str) {
    fs::write(path, content).expect("write script");
    let mut perms = fs::metadata(path).expect("metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).expect("chmod +x");
}

fn runner_bin() -> &'static str {
    env!("CARGO_BIN_EXE_ichor-bench-runner")
}

fn create_sample_workloads(dir: &Path) {
    // Workload 1: tiny_sum (prints 5050)
    fs::write(
        dir.join("tiny_sum.rs"),
        "fn main() { let mut s: i64 = 0; let mut i: i64 = 1; while i <= 100 { s += i; i += 1; } println!(\"{}\", s); }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tiny_sum.ichor"),
        "fn main() { println_i64(5050); }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tiny_sum.blood"),
        "namespace bench\npub fn main() { /* 5050 */ }\n",
    )
    .unwrap();

    // Workload 2: tiny_xor (prints 42)
    fs::write(
        dir.join("tiny_xor.rs"),
        "fn main() { println!(\"{}\", 42); }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tiny_xor.ichor"),
        "fn main() { println_i64(42); }\n",
    )
    .unwrap();
    fs::write(
        dir.join("tiny_xor.blood"),
        "namespace bench\npub fn main() { /* 42 */ }\n",
    )
    .unwrap();
}

fn create_mock_ichor(path: &Path) {
    // Accepts: --version OR build <src.ichor> ... -o <out>
    let script = r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "--version" ]]; then
  echo "ichor 0.1.0-mock"
  exit 0
fi
SRC=""
OUT=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    build) shift; SRC="$1" ;;
    -o) shift; OUT="$1" ;;
  esac
  shift || true
done
if grep -q "5050" "$SRC"; then
  VAL="5050"
else
  VAL="42"
fi
cat > "$OUT" <<EOF
#!/usr/bin/env bash
echo "$VAL"
EOF
chmod +x "$OUT"
"#;
    write_executable(path, script);
}

fn create_mock_blood(path: &Path, override_output: Option<&str>) {
    // Accepts: --version OR --db <dir> build --release -o <out> (run inside pkg dir containing main.blood)
    let body = if let Some(forced) = override_output {
        format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${{1:-}}" == "--version" ]]; then
  echo "blood 0.0.30-mock"
  exit 0
fi
OUT=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-o" ]]; then shift; OUT="$1"; fi
  shift || true
done
cat > "$OUT" <<'EOF'
#!/usr/bin/env bash
echo "{forced}"
EOF
chmod +x "$OUT"
"#,
            forced = forced
        )
    } else {
        r#"#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "--version" ]]; then
  echo "blood 0.0.30-mock"
  exit 0
fi
OUT=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "-o" ]]; then shift; OUT="$1"; fi
  shift || true
done
if grep -q "5050" main.blood; then
  VAL="5050"
else
  VAL="42"
fi
cat > "$OUT" <<EOF
#!/usr/bin/env bash
echo "$VAL"
EOF
chmod +x "$OUT"
"#
        .to_string()
    };
    write_executable(path, &body);
}

#[test]
fn test_run_without_blood_marks_blood_skipped_and_verifies_rust_flags() {
    let tmp = TempDir::new("no_blood");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let mock_ichor = tmp.path.join("mock_ichor");
    create_mock_ichor(&mock_ichor);
    let report_path = tmp.path.join("report.json");

    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--blood-bin",
            "none",
            "--warmup",
            "1",
            "--samples",
            "3",
            "--output-json",
            report_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ichor-bench-runner");

    assert!(
        output.status.success(),
        "expected success without blood, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let raw = fs::read_to_string(&report_path).expect("read report.json");
    let doc = parse_json(&raw).expect("valid JSON");
    assert_eq!(
        doc.get("schema_version").and_then(|v| v.as_str()),
        Some("1.0.0")
    );

    // Verify Rust compiler flags match -C opt-level=3 -C target-cpu=native
    let rust_flags: Vec<&str> = doc
        .get("compilers")
        .and_then(|c| c.get("rust"))
        .and_then(|r| r.get("flags"))
        .and_then(|f| f.as_array())
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert_eq!(rust_flags, vec!["-C", "opt-level=3", "-C", "target-cpu=native"]);

    // Verify blood compiler and per-workload targets are marked skipped
    assert_eq!(
        doc.get("compilers")
            .and_then(|c| c.get("blood"))
            .and_then(|b| b.get("status"))
            .and_then(|s| s.as_str()),
        Some("skipped")
    );

    let workloads = doc.get("workloads").and_then(|v| v.as_array()).unwrap();
    assert_eq!(workloads.len(), 2);
    for wl in workloads {
        assert_eq!(wl.get("parity_verified").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(
            wl.get("targets")
                .and_then(|t| t.get("blood"))
                .and_then(|b| b.get("status"))
                .and_then(|s| s.as_str()),
            Some("skipped")
        );
        assert!(wl
            .get("targets")
            .and_then(|t| t.get("rust"))
            .and_then(|r| r.get("runtime"))
            .and_then(|rt| rt.get("median_ms"))
            .and_then(|v| v.as_f64())
            .is_some());
    }

    let summary = doc.get("summary").unwrap();
    assert!(summary
        .get("geomean_ichor_vs_rust")
        .and_then(|v| v.as_f64())
        .is_some());
    assert!(summary
        .get("geomean_ichor_vs_blood")
        .and_then(|v| v.as_f64())
        .is_none());
}

#[test]
fn test_run_with_ichor_rust_and_blood_computes_both_geomeans() {
    let tmp = TempDir::new("all_three");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let mock_ichor = tmp.path.join("mock_ichor");
    let mock_blood = tmp.path.join("mock_blood");
    create_mock_ichor(&mock_ichor);
    create_mock_blood(&mock_blood, None);
    let report_path = tmp.path.join("report_all.json");

    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--blood-bin",
            mock_blood.to_str().unwrap(),
            "--warmup",
            "1",
            "--samples",
            "3",
            "--output-json",
            report_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ichor-bench-runner");

    assert!(
        output.status.success(),
        "expected success with all 3 compilers, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let doc = parse_json(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let summary = doc.get("summary").unwrap();
    let gm_rust = summary
        .get("geomean_ichor_vs_rust")
        .and_then(|v| v.as_f64())
        .expect("geomean_ichor_vs_rust should be present");
    let gm_blood = summary
        .get("geomean_ichor_vs_blood")
        .and_then(|v| v.as_f64())
        .expect("geomean_ichor_vs_blood should be present");
    assert!(gm_rust > 0.0 && gm_rust.is_finite());
    assert!(gm_blood > 0.0 && gm_blood.is_finite());
}

#[test]
fn test_run_with_missing_ichor_handles_gracefully() {
    let tmp = TempDir::new("missing_ichor");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let report_path = tmp.path.join("report_no_ichor.json");
    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            "/nonexistent/path/to/ichor",
            "--blood-bin",
            "none",
            "--warmup",
            "0",
            "--samples",
            "2",
            "--output-json",
            report_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ichor-bench-runner");

    assert!(
        output.status.success(),
        "expected graceful skip when ichor is missing, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc = parse_json(&fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(
        doc.get("compilers")
            .and_then(|c| c.get("ichor"))
            .and_then(|i| i.get("status"))
            .and_then(|s| s.as_str()),
        Some("skipped")
    );
}

#[test]
fn test_parity_mismatch_fails_loudly() {
    let tmp = TempDir::new("parity_fail");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let mock_ichor = tmp.path.join("mock_ichor");
    let bad_blood = tmp.path.join("bad_blood");
    create_mock_ichor(&mock_ichor);
    create_mock_blood(&bad_blood, Some("999999"));

    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--blood-bin",
            bad_blood.to_str().unwrap(),
            "--warmup",
            "0",
            "--samples",
            "1",
        ])
        .output()
        .expect("run ichor-bench-runner");

    assert!(!output.status.success(), "expected non-zero exit on parity mismatch");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("parity mismatch"),
        "expected parity mismatch error message, got: {}",
        stderr
    );
}

#[test]
fn test_baseline_compare_exits_nonzero_on_simulated_regression() {
    let tmp = TempDir::new("compare_gate");
    let base_path = tmp.path.join("baseline.json");
    let good_path = tmp.path.join("good.json");
    let bad_path = tmp.path.join("regressed.json");

    let base_json = r#"{
  "schema_version": "1.0.0",
  "summary": {
    "geomean_ichor_vs_rust": 1.0000,
    "geomean_ichor_vs_blood": 0.9000
  },
  "workloads": [
    { "name": "sum_loop", "ratios": { "ichor_vs_rust": 1.0000 } }
  ]
}"#;
    let good_json = r#"{
  "schema_version": "1.0.0",
  "summary": {
    "geomean_ichor_vs_rust": 1.0800,
    "geomean_ichor_vs_blood": 0.9200
  },
  "workloads": [
    { "name": "sum_loop", "ratios": { "ichor_vs_rust": 1.0800 } }
  ]
}"#;
    let bad_json = r#"{
  "schema_version": "1.0.0",
  "summary": {
    "geomean_ichor_vs_rust": 1.2500,
    "geomean_ichor_vs_blood": 0.9200
  },
  "workloads": [
    { "name": "sum_loop", "ratios": { "ichor_vs_rust": 1.2500 } }
  ]
}"#;

    fs::write(&base_path, base_json).unwrap();
    fs::write(&good_path, good_json).unwrap();
    fs::write(&bad_path, bad_json).unwrap();

    // +8% <= 10% threshold + 5% noise margin => PASS (exit 0)
    let pass_out = Command::new(runner_bin())
        .args([
            "compare",
            "--baseline",
            base_path.to_str().unwrap(),
            "--current",
            good_path.to_str().unwrap(),
            "--threshold-pct",
            "10",
            "--noise-margin-pct",
            "5",
        ])
        .output()
        .expect("run compare pass");
    assert!(
        pass_out.status.success(),
        "expected compare pass, stdout: {}, stderr: {}",
        String::from_utf8_lossy(&pass_out.stdout),
        String::from_utf8_lossy(&pass_out.stderr)
    );

    // +25% > 10% threshold + 5% noise margin => FAIL (non-zero exit)
    let fail_out = Command::new(runner_bin())
        .args([
            "compare",
            "--baseline",
            base_path.to_str().unwrap(),
            "--current",
            bad_path.to_str().unwrap(),
            "--threshold-pct",
            "10",
            "--noise-margin-pct",
            "5",
        ])
        .output()
        .expect("run compare fail");
    assert!(
        !fail_out.status.success(),
        "expected non-zero exit on simulated 25% regression"
    );
    let stdout = String::from_utf8_lossy(&fail_out.stdout);
    assert!(
        stdout.contains("REGRESSION") && stdout.contains("Overall gate: FAIL"),
        "expected regression report on stdout, got: {}",
        stdout
    );
}

#[test]
fn test_require_blood_fails_when_blood_unavailable() {
    let tmp = TempDir::new("require_blood");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let mock_ichor = tmp.path.join("mock_ichor");
    create_mock_ichor(&mock_ichor);

    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--blood-bin",
            "none",
            "--require-blood",
            "--warmup",
            "0",
            "--samples",
            "1",
        ])
        .output()
        .expect("run ichor-bench-runner");

    assert!(
        !output.status.success(),
        "expected non-zero exit when --require-blood is set and blood is unavailable"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--require-blood"),
        "expected --require-blood error message, got: {}",
        stderr
    );
}

#[test]
fn test_compare_single_workload_regression_fails_with_passing_geomean() {
    let tmp = TempDir::new("compare_wl_gate");
    let base_path = tmp.path.join("baseline.json");
    let cur_path = tmp.path.join("current.json");
    let md_path = tmp.path.join("summary.md");

    let base_json = r#"{
  "schema_version": "1.0.0",
  "summary": {
    "geomean_ichor_vs_rust": 1.0000,
    "geomean_ichor_vs_blood": 0.9000
  },
  "workloads": [
    { "name": "sum_loop", "ratios": { "ichor_vs_rust": 1.0000 } },
    { "name": "vec_fma", "ratios": { "ichor_vs_rust": 1.0000 } }
  ]
}"#;
    let cur_json = r#"{
  "schema_version": "1.0.0",
  "summary": {
    "geomean_ichor_vs_rust": 1.0200,
    "geomean_ichor_vs_blood": 0.9000
  },
  "workloads": [
    { "name": "sum_loop", "ratios": { "ichor_vs_rust": 1.1500 } },
    { "name": "vec_fma", "ratios": { "ichor_vs_rust": 0.9000 } }
  ]
}"#;

    fs::write(&base_path, base_json).unwrap();
    fs::write(&cur_path, cur_json).unwrap();

    let out = Command::new(runner_bin())
        .args([
            "compare",
            "--baseline",
            base_path.to_str().unwrap(),
            "--current",
            cur_path.to_str().unwrap(),
            "--threshold-pct",
            "5",
            "--workload-threshold-pct",
            "7",
            "--noise-margin-pct",
            "3",
            "--markdown-summary",
            md_path.to_str().unwrap(),
        ])
        .output()
        .expect("run compare with workload threshold");

    assert!(
        !out.status.success(),
        "expected non-zero exit when sum_loop regresses +15% (> 7% + 3%)"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("[REGRESSION] sum_loop"));
    assert!(stdout.contains("[PASS] vec_fma"));
    assert!(stdout.contains("Overall gate: FAIL"));

    let md = fs::read_to_string(&md_path).expect("read markdown summary");
    assert!(md.contains("Per-Workload Regression Checks"));
    assert!(md.contains("| `sum_loop` |"));
    assert!(md.contains("| FAIL |"));
}

#[test]
fn test_sessions_extended_stats_binary_metadata_and_markdown() {
    let tmp = TempDir::new("sessions_meta");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let mock_ichor = tmp.path.join("mock_ichor");
    let mock_blood = tmp.path.join("mock_blood");
    create_mock_ichor(&mock_ichor);
    create_mock_blood(&mock_blood, None);
    let report_path = tmp.path.join("report_sessions.json");
    let md_path = tmp.path.join("report_sessions.md");

    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--blood-bin",
            mock_blood.to_str().unwrap(),
            "--warmup",
            "1",
            "--samples",
            "3",
            "--sessions",
            "2",
            "--output-json",
            report_path.to_str().unwrap(),
            "--markdown-summary",
            md_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ichor-bench-runner");

    assert!(
        output.status.success(),
        "expected success with --sessions 2, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let doc = parse_json(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let cfg = doc.get("config").unwrap();
    assert_eq!(cfg.get("sessions").and_then(|v| v.as_f64()), Some(2.0));
    assert_eq!(
        cfg.get("normalize_strip").and_then(|v| v.as_bool()),
        Some(true)
    );

    let workloads = doc.get("workloads").and_then(|v| v.as_array()).unwrap();
    assert_eq!(workloads.len(), 2);
    for wl in workloads {
        let rust_target = wl.get("targets").and_then(|t| t.get("rust")).unwrap();
        let rt = rust_target.get("runtime").unwrap();
        assert_eq!(
            rt.get("samples_ms").and_then(|v| v.as_array()).unwrap().len(),
            6,
            "3 samples * 2 sessions = 6 pooled samples"
        );
        assert!(rt.get("mean_ms").and_then(|v| v.as_f64()).is_some());
        assert!(rt.get("variance_ms2").and_then(|v| v.as_f64()).is_some());
        assert!(rt.get("stddev_ms").and_then(|v| v.as_f64()).is_some());
        assert!(rt.get("cv_pct").and_then(|v| v.as_f64()).is_some());
        assert_eq!(
            rt.get("ci95_ms").and_then(|v| v.as_array()).unwrap().len(),
            2
        );
        assert!(rt.get("high_variance").and_then(|v| v.as_bool()).is_some());
        assert_eq!(
            rt.get("session_medians_ms")
                .and_then(|v| v.as_array())
                .unwrap()
                .len(),
            2
        );

        let meta = rust_target.get("binary_metadata").unwrap();
        assert_eq!(
            meta.get("optimization_level").and_then(|v| v.as_str()),
            Some("O3")
        );
        assert_eq!(
            meta.get("target_cpu").and_then(|v| v.as_str()),
            Some("native")
        );
        assert!(meta.get("size_bytes").and_then(|v| v.as_f64()).unwrap() > 0.0);

        let ratio_stats = wl
            .get("ratios")
            .and_then(|r| r.get("ichor_vs_rust_stats"))
            .unwrap();
        assert_eq!(
            ratio_stats
                .get("ci95")
                .and_then(|v| v.as_array())
                .unwrap()
                .len(),
            2
        );
        assert!(ratio_stats
            .get("inconclusive")
            .and_then(|v| v.as_bool())
            .is_some());

        let conds = wl.get("comparison_conditions").unwrap();
        assert!(conds.get("apples_to_apples").and_then(|v| v.as_bool()).is_some());
        assert!(conds.get("mismatches").and_then(|v| v.as_array()).is_some());
        assert!(conds.get("notes").and_then(|v| v.as_array()).is_some());
    }

    let md = fs::read_to_string(&md_path).expect("read markdown report");
    assert!(md.contains("Binary Metadata & Apples-to-Apples Comparison Conditions"));
    assert!(md.contains("Statistical Rigor & Binary Fairness"));
    assert!(md.contains("95% CI"));
}

#[test]
fn test_strict_binary_parity_fails_on_opt_mismatch() {
    let tmp = TempDir::new("strict_parity");
    let wl_dir = tmp.path.join("workloads");
    fs::create_dir_all(&wl_dir).unwrap();
    create_sample_workloads(&wl_dir);

    let mock_ichor = tmp.path.join("mock_ichor");
    create_mock_ichor(&mock_ichor);

    // Cranelift backend implies O0/unoptimized vs rustc -C opt-level=3 -> opt-level mismatch
    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--ichor-backend",
            "cranelift",
            "--blood-bin",
            "none",
            "--strict-binary-parity",
            "--warmup",
            "0",
            "--samples",
            "2",
        ])
        .output()
        .expect("run ichor-bench-runner with strict-binary-parity");

    assert!(
        !output.status.success(),
        "expected non-zero exit when --strict-binary-parity sees optimization mismatch"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("binary comparison condition mismatch")
            && stderr.contains("optimization_level mismatch"),
        "expected binary comparison mismatch error message, got: {}",
        stderr
    );
}

#[test]
fn test_directory_based_multi_module_workload_discovery() {
    let tmp = TempDir::new("multi_mod");
    let wl_dir = tmp.path.join("workloads");
    let mod_dir = wl_dir.join("multi_mod");
    fs::create_dir_all(&mod_dir).unwrap();

    fs::write(
        mod_dir.join("helper.rs"),
        "pub fn val() -> i64 { 5050 }\n",
    )
    .unwrap();
    fs::write(
        mod_dir.join("main.rs"),
        "mod helper;\nfn main() { println!(\"{}\", helper::val()); }\n",
    )
    .unwrap();
    fs::write(
        mod_dir.join("main.ichor"),
        "fn main() { println_i64(5050); }\n",
    )
    .unwrap();
    fs::write(
        mod_dir.join("main.blood"),
        "namespace bench\npub fn main() { /* 5050 */ }\n",
    )
    .unwrap();

    let mock_ichor = tmp.path.join("mock_ichor");
    let mock_blood = tmp.path.join("mock_blood");
    create_mock_ichor(&mock_ichor);
    create_mock_blood(&mock_blood, None);
    let report_path = tmp.path.join("report_multi.json");

    let output = Command::new(runner_bin())
        .args([
            "run",
            "--workloads-dir",
            wl_dir.to_str().unwrap(),
            "--ichor-bin",
            mock_ichor.to_str().unwrap(),
            "--blood-bin",
            mock_blood.to_str().unwrap(),
            "--warmup",
            "0",
            "--samples",
            "2",
            "--output-json",
            report_path.to_str().unwrap(),
        ])
        .output()
        .expect("run ichor-bench-runner on directory workload");

    assert!(
        output.status.success(),
        "expected success on directory-based multi-module workload, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let doc = parse_json(&fs::read_to_string(&report_path).unwrap()).unwrap();
    let workloads = doc.get("workloads").and_then(|v| v.as_array()).unwrap();
    assert_eq!(workloads.len(), 1);
    assert_eq!(
        workloads[0].get("name").and_then(|v| v.as_str()),
        Some("multi_mod")
    );
    assert_eq!(
        workloads[0]
            .get("parity_verified")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
}

