use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::json::JsonValue;
use crate::stats::{compute_runtime_stats, fnv1a_64_hex, geometric_mean, safe_ratio, RuntimeStats};
use crate::sysinfo::{
    collect_host_info, current_timestamp_utc, detect_git_commit, probe_version, HostInfo,
};

pub const SCHEMA_VERSION: &str = "1.0.0";
pub const RUST_BASELINE_FLAGS: &[&str] = &["-C", "opt-level=3", "-C", "target-cpu=native"];

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct RunConfig {
    pub workloads_dir: PathBuf,
    pub workload_filter: Option<Vec<String>>,
    pub warmup: usize,
    pub samples: usize,
    pub ichor_bin: Option<String>,
    pub ichor_backend: String,
    pub rustc_bin: Option<String>,
    pub blood_bin: Option<String>,
    pub require_blood: bool,
    pub cpu_core: Option<usize>,
    pub disable_taskset: bool,
}

#[derive(Debug, Clone)]
pub struct CompilerInfo {
    pub status: String, // "available" | "skipped"
    pub binary: Option<String>,
    pub version: Option<String>,
    pub backend: Option<String>,
    pub flags: Vec<String>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TargetResult {
    pub status: String, // "ok" | "skipped" | "error"
    pub reason: Option<String>,
    pub compile_ms: Option<f64>,
    pub runtime: Option<RuntimeStats>,
    pub stdout: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkloadRatios {
    pub ichor_vs_rust: Option<f64>,
    pub rust_over_ichor_speedup: Option<f64>,
    pub ichor_vs_blood: Option<f64>,
    pub blood_over_ichor_speedup: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct WorkloadReport {
    pub name: String,
    pub category: String,
    pub parity_verified: bool,
    pub verified_stdout: Option<String>,
    pub stdout_checksum_fnv1a64: Option<String>,
    pub ichor: TargetResult,
    pub rust: TargetResult,
    pub blood: TargetResult,
    pub ratios: WorkloadRatios,
}

#[derive(Debug, Clone)]
pub struct SummaryReport {
    pub workloads_total: usize,
    pub workloads_parity_verified: usize,
    pub geomean_ichor_vs_rust: Option<f64>,
    pub geomean_speedup_vs_rust: Option<f64>,
    pub geomean_ichor_vs_blood: Option<f64>,
    pub geomean_speedup_vs_blood: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct BenchmarkReport {
    pub schema_version: String,
    pub timestamp_utc: String,
    pub git_commit: String,
    pub host: HostInfo,
    pub ichor_compiler: CompilerInfo,
    pub rust_compiler: CompilerInfo,
    pub blood_compiler: CompilerInfo,
    pub warmup: usize,
    pub samples: usize,
    pub workloads_dir: String,
    pub workloads: Vec<WorkloadReport>,
    pub summary: SummaryReport,
}

#[derive(Debug, Clone)]
struct WorkloadSources {
    name: String,
    category: String,
    ichor_src: PathBuf,
    rust_src: PathBuf,
    blood_src: Option<PathBuf>,
}

impl BenchmarkReport {
    pub fn to_json(&self) -> JsonValue {
        let host_json = JsonValue::obj(vec![
            ("os", JsonValue::str_val(&self.host.os)),
            ("arch", JsonValue::str_val(&self.host.arch)),
            ("cpu_model", JsonValue::str_val(&self.host.cpu_model)),
            ("cpu_cores", JsonValue::num(self.host.cpu_cores as f64)),
            (
                "simd_flags",
                JsonValue::Array(
                    self.host
                        .simd_flags
                        .iter()
                        .map(JsonValue::str_val)
                        .collect(),
                ),
            ),
        ]);

        let compilers_json = JsonValue::obj(vec![
            ("ichor", compiler_to_json(&self.ichor_compiler)),
            ("rust", compiler_to_json(&self.rust_compiler)),
            ("blood", compiler_to_json(&self.blood_compiler)),
        ]);

        let config_json = JsonValue::obj(vec![
            ("warmup", JsonValue::num(self.warmup as f64)),
            ("samples", JsonValue::num(self.samples as f64)),
            ("workloads_dir", JsonValue::str_val(&self.workloads_dir)),
        ]);

        let workloads_json = JsonValue::Array(
            self.workloads
                .iter()
                .map(|w| {
                    JsonValue::obj(vec![
                        ("name", JsonValue::str_val(&w.name)),
                        ("category", JsonValue::str_val(&w.category)),
                        ("parity_verified", JsonValue::Bool(w.parity_verified)),
                        (
                            "verified_stdout",
                            JsonValue::opt_str(w.verified_stdout.as_deref()),
                        ),
                        (
                            "stdout_checksum_fnv1a64",
                            JsonValue::opt_str(w.stdout_checksum_fnv1a64.as_deref()),
                        ),
                        (
                            "targets",
                            JsonValue::obj(vec![
                                ("ichor", target_to_json(&w.ichor)),
                                ("rust", target_to_json(&w.rust)),
                                ("blood", target_to_json(&w.blood)),
                            ]),
                        ),
                        (
                            "ratios",
                            JsonValue::obj(vec![
                                ("ichor_vs_rust", JsonValue::opt_num(w.ratios.ichor_vs_rust)),
                                (
                                    "rust_over_ichor_speedup",
                                    JsonValue::opt_num(w.ratios.rust_over_ichor_speedup),
                                ),
                                ("ichor_vs_blood", JsonValue::opt_num(w.ratios.ichor_vs_blood)),
                                (
                                    "blood_over_ichor_speedup",
                                    JsonValue::opt_num(w.ratios.blood_over_ichor_speedup),
                                ),
                            ]),
                        ),
                    ])
                })
                .collect(),
        );

        let summary_json = JsonValue::obj(vec![
            (
                "workloads_total",
                JsonValue::num(self.summary.workloads_total as f64),
            ),
            (
                "workloads_parity_verified",
                JsonValue::num(self.summary.workloads_parity_verified as f64),
            ),
            (
                "geomean_ichor_vs_rust",
                JsonValue::opt_num(self.summary.geomean_ichor_vs_rust),
            ),
            (
                "geomean_speedup_vs_rust",
                JsonValue::opt_num(self.summary.geomean_speedup_vs_rust),
            ),
            (
                "geomean_ichor_vs_blood",
                JsonValue::opt_num(self.summary.geomean_ichor_vs_blood),
            ),
            (
                "geomean_speedup_vs_blood",
                JsonValue::opt_num(self.summary.geomean_speedup_vs_blood),
            ),
        ]);

        JsonValue::obj(vec![
            ("schema_version", JsonValue::str_val(&self.schema_version)),
            ("timestamp_utc", JsonValue::str_val(&self.timestamp_utc)),
            ("git_commit", JsonValue::str_val(&self.git_commit)),
            ("host", host_json),
            ("compilers", compilers_json),
            ("config", config_json),
            ("workloads", workloads_json),
            ("summary", summary_json),
        ])
    }

    pub fn render_table(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "Ichor Runtime Benchmark Report (schema v{}, commit {})\n",
            self.schema_version,
            short_sha(&self.git_commit)
        ));
        out.push_str(&format!(
            "Host: {} ({} cores, {}/{}) | SIMD: {}\n",
            self.host.cpu_model,
            self.host.cpu_cores,
            self.host.os,
            self.host.arch,
            if self.host.simd_flags.is_empty() {
                "none".to_string()
            } else {
                self.host.simd_flags.join(", ")
            }
        ));
        out.push_str(&format!(
            "Compilers: ichor={} | rust={} | blood={}\n",
            compiler_badge(&self.ichor_compiler),
            compiler_badge(&self.rust_compiler),
            compiler_badge(&self.blood_compiler)
        ));
        out.push_str(&format!(
            "Config: warmup={}, samples={}\n\n",
            self.warmup, self.samples
        ));

        out.push_str(&format!(
            "{:<14} {:<10} {:<16} {:>16} {:>16} {:>16} {:>11} {:>11}\n",
            "Workload",
            "Category",
            "Checksum",
            "Rust ms [IQR]",
            "Ichor ms [IQR]",
            "Blood ms [IQR]",
            "Ichor/Rust",
            "Ichor/Blood"
        ));
        out.push_str(&"-".repeat(118));
        out.push('\n');

        for w in &self.workloads {
            let chk = w
                .stdout_checksum_fnv1a64
                .as_deref()
                .map(|s| &s[..s.len().min(12)])
                .unwrap_or("n/a");
            out.push_str(&format!(
                "{:<14} {:<10} {:<16} {:>16} {:>16} {:>16} {:>11} {:>11}\n",
                w.name,
                w.category,
                chk,
                format_target_cell(&w.rust),
                format_target_cell(&w.ichor),
                format_target_cell(&w.blood),
                format_ratio_cell(w.ratios.ichor_vs_rust),
                format_ratio_cell(w.ratios.ichor_vs_blood),
            ));
        }

        out.push_str(&"-".repeat(118));
        out.push('\n');
        out.push_str(&format!(
            "Geometric Mean Ratio (lower is faster for Ichor): Ichor/Rust = {} (speedup {}) | Ichor/Blood = {} (speedup {})\n",
            format_ratio_cell(self.summary.geomean_ichor_vs_rust),
            format_speedup_cell(self.summary.geomean_speedup_vs_rust),
            format_ratio_cell(self.summary.geomean_ichor_vs_blood),
            format_speedup_cell(self.summary.geomean_speedup_vs_blood),
        ));
        out
    }

    pub fn render_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("## Ichor Runtime Benchmark Summary\n\n");
        out.push_str(&format!(
            "- **Commit**: `{}`\n- **Host**: `{}` ({} cores, `{}/{}`)\n- **SIMD**: `{}`\n- **Config**: warmup `{}`, samples `{}`\n",
            short_sha(&self.git_commit),
            self.host.cpu_model,
            self.host.cpu_cores,
            self.host.os,
            self.host.arch,
            if self.host.simd_flags.is_empty() {
                "none".to_string()
            } else {
                self.host.simd_flags.join(", ")
            },
            self.warmup,
            self.samples,
        ));
        out.push_str(&format!(
            "- **Compilers**: ichor `{}`, rust `{}` (`-C opt-level=3 -C target-cpu=native`), blood `{}`\n\n",
            compiler_badge(&self.ichor_compiler),
            compiler_badge(&self.rust_compiler),
            compiler_badge(&self.blood_compiler),
        ));

        out.push_str("| Workload | Category | Parity | Rust ms [IQR] | Ichor ms [IQR] | Blood ms [IQR] | Ichor/Rust | Ichor/Blood |\n");
        out.push_str("| --- | --- | :---: | ---: | ---: | ---: | ---: | ---: |\n");
        for w in &self.workloads {
            out.push_str(&format!(
                "| `{}` | {} | {} | {} | {} | {} | {} | {} |\n",
                w.name,
                w.category,
                if w.parity_verified { "PASS" } else { "FAIL" },
                format_target_cell(&w.rust),
                format_target_cell(&w.ichor),
                format_target_cell(&w.blood),
                format_ratio_cell(w.ratios.ichor_vs_rust),
                format_ratio_cell(w.ratios.ichor_vs_blood),
            ));
        }

        out.push_str(&format!(
            "\n**Geometric Mean Ratios** (`< 1.000x` = Ichor faster): Ichor/Rust = **{}** (speedup **{}**) | Ichor/Blood = **{}** (speedup **{}**)\n",
            format_ratio_cell(self.summary.geomean_ichor_vs_rust),
            format_speedup_cell(self.summary.geomean_speedup_vs_rust),
            format_ratio_cell(self.summary.geomean_ichor_vs_blood),
            format_speedup_cell(self.summary.geomean_speedup_vs_blood),
        ));
        out
    }
}

fn compiler_to_json(c: &CompilerInfo) -> JsonValue {
    JsonValue::obj(vec![
        ("status", JsonValue::str_val(&c.status)),
        ("binary", JsonValue::opt_str(c.binary.as_deref())),
        ("version", JsonValue::opt_str(c.version.as_deref())),
        ("backend", JsonValue::opt_str(c.backend.as_deref())),
        (
            "flags",
            JsonValue::Array(c.flags.iter().map(JsonValue::str_val).collect()),
        ),
        ("reason", JsonValue::opt_str(c.reason.as_deref())),
    ])
}

fn target_to_json(t: &TargetResult) -> JsonValue {
    let runtime_json = match &t.runtime {
        Some(r) => JsonValue::obj(vec![
            ("n", JsonValue::num(r.n as f64)),
            ("median_ms", JsonValue::num(round4(r.median_ms))),
            ("q1_ms", JsonValue::num(round4(r.q1_ms))),
            ("q3_ms", JsonValue::num(round4(r.q3_ms))),
            ("iqr_ms", JsonValue::num(round4(r.iqr_ms))),
            ("min_ms", JsonValue::num(round4(r.min_ms))),
            ("max_ms", JsonValue::num(round4(r.max_ms))),
            (
                "samples_ms",
                JsonValue::Array(
                    r.samples_ms
                        .iter()
                        .map(|s| JsonValue::num(round4(*s)))
                        .collect(),
                ),
            ),
        ]),
        None => JsonValue::Null,
    };

    JsonValue::obj(vec![
        ("status", JsonValue::str_val(&t.status)),
        ("reason", JsonValue::opt_str(t.reason.as_deref())),
        ("compile_ms", JsonValue::opt_num(t.compile_ms.map(round4))),
        ("runtime", runtime_json),
    ])
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

fn compiler_badge(c: &CompilerInfo) -> String {
    if c.status == "available" {
        c.version
            .clone()
            .unwrap_or_else(|| "available".to_string())
    } else {
        format!(
            "skipped ({})",
            c.reason.as_deref().unwrap_or("unavailable")
        )
    }
}

fn format_target_cell(t: &TargetResult) -> String {
    if t.status == "ok" {
        if let Some(r) = &t.runtime {
            return format!("{:.2} [{:.2}]", r.median_ms, r.iqr_ms);
        }
    }
    t.status.clone()
}

fn format_ratio_cell(r: Option<f64>) -> String {
    match r {
        Some(v) => format!("{:.4}x", v),
        None => "n/a".to_string(),
    }
}

fn format_speedup_cell(r: Option<f64>) -> String {
    match r {
        Some(v) => format!("{:.3}x", v),
        None => "n/a".to_string(),
    }
}

pub fn resolve_default_workloads_dir() -> PathBuf {
    let candidates = [
        PathBuf::from("benchmarks/workloads"),
        PathBuf::from("workloads"),
        PathBuf::from("../workloads"),
    ];
    for cand in &candidates {
        if cand.is_dir() {
            return cand.clone();
        }
    }
    PathBuf::from("benchmarks/workloads")
}

fn is_executable_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = fs::metadata(path) {
            return (meta.permissions().mode() & 0o111) != 0;
        }
        false
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn absolutize_preserve_symlink(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    }
}

fn find_on_path(bin_name: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let cand = dir.join(bin_name);
        if is_executable_file(&cand) {
            return Some(cand);
        }
    }
    None
}

fn ichor_backend_flags(backend: &str) -> Result<Vec<String>, String> {
    match backend {
        "llvm" | "release" => Ok(vec!["--release".to_string()]),
        "c" => Ok(vec!["--backend=c".to_string(), "--opt=3".to_string()]),
        "native" => Ok(vec!["--backend=native".to_string(), "--opt=3".to_string()]),
        "cranelift" => Ok(vec![
            "--backend=cranelift".to_string(),
            "--opt=0".to_string(),
        ]),
        other => Err(format!(
            "unsupported --ichor-backend '{}'; expected one of: llvm, c, native, cranelift",
            other
        )),
    }
}

fn detect_ichor_compiler(explicit: Option<&str>, backend: &str) -> Result<CompilerInfo, String> {
    let flags = ichor_backend_flags(backend)?;
    if let Some(spec) = explicit {
        if spec.eq_ignore_ascii_case("none") {
            return Ok(CompilerInfo {
                status: "skipped".to_string(),
                binary: None,
                version: None,
                backend: Some(backend.to_string()),
                flags,
                reason: Some("disabled via --ichor-bin=none".to_string()),
            });
        }
        let p = PathBuf::from(spec);
        if is_executable_file(&p) {
            let abs = absolutize_preserve_symlink(&p);
            let ver = probe_version(&abs, &["--version"]);
            return Ok(CompilerInfo {
                status: "available".to_string(),
                binary: Some(abs.to_string_lossy().into_owned()),
                version: Some(ver),
                backend: Some(backend.to_string()),
                flags,
                reason: None,
            });
        }
        return Ok(CompilerInfo {
            status: "skipped".to_string(),
            binary: None,
            version: None,
            backend: Some(backend.to_string()),
            flags,
            reason: Some(format!("specified ichor binary not found: {}", spec)),
        });
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(env_bin) = env::var("ICHOR_BIN") {
        if !env_bin.trim().is_empty() {
            candidates.push(PathBuf::from(env_bin));
        }
    }
    candidates.extend([
        PathBuf::from("target/release/ichor"),
        PathBuf::from("../target/release/ichor"),
        PathBuf::from("../../target/release/ichor"),
        PathBuf::from("target/debug/ichor"),
        PathBuf::from("../target/debug/ichor"),
        PathBuf::from("../../target/debug/ichor"),
    ]);
    if let Some(p) = find_on_path("ichor") {
        candidates.push(p);
    }

    for cand in candidates {
        if is_executable_file(&cand) {
            let abs = absolutize_preserve_symlink(&cand);
            let ver = probe_version(&abs, &["--version"]);
            return Ok(CompilerInfo {
                status: "available".to_string(),
                binary: Some(abs.to_string_lossy().into_owned()),
                version: Some(ver),
                backend: Some(backend.to_string()),
                flags,
                reason: None,
            });
        }
    }

    Ok(CompilerInfo {
        status: "skipped".to_string(),
        binary: None,
        version: None,
        backend: Some(backend.to_string()),
        flags,
        reason: Some(
            "ichor compiler binary not found (build with `cargo build --release -p ichor-cli` or pass --ichor-bin)"
                .to_string(),
        ),
    })
}

fn detect_rust_compiler(explicit: Option<&str>) -> CompilerInfo {
    let flags: Vec<String> = RUST_BASELINE_FLAGS.iter().map(|s| s.to_string()).collect();
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(spec) = explicit {
        candidates.push(PathBuf::from(spec));
    } else {
        if let Ok(env_bin) = env::var("RUSTC") {
            let trimmed = env_bin.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if p.components().count() > 1 {
                    candidates.push(p);
                } else if let Some(found) = find_on_path(trimmed) {
                    candidates.push(found);
                }
            }
        }
        if let Some(p) = find_on_path("rustc") {
            candidates.push(p);
        }
    }

    for cand in candidates {
        if is_executable_file(&cand) {
            let abs = absolutize_preserve_symlink(&cand);
            let ver = probe_version(&abs, &["--version"]);
            return CompilerInfo {
                status: "available".to_string(),
                binary: Some(abs.to_string_lossy().into_owned()),
                version: Some(ver),
                backend: Some("llvm".to_string()),
                flags,
                reason: None,
            };
        }
    }

    CompilerInfo {
        status: "skipped".to_string(),
        binary: None,
        version: None,
        backend: Some("llvm".to_string()),
        flags,
        reason: Some("rustc binary not found on PATH".to_string()),
    }
}

fn detect_blood_compiler(explicit: Option<&str>) -> CompilerInfo {
    let flags = vec!["build".to_string(), "--release".to_string()];
    if let Some(spec) = explicit {
        if spec.eq_ignore_ascii_case("none") {
            return CompilerInfo {
                status: "skipped".to_string(),
                binary: None,
                version: None,
                backend: None,
                flags,
                reason: Some("disabled via --blood-bin=none".to_string()),
            };
        }
        let p = PathBuf::from(spec);
        if is_executable_file(&p) {
            let abs = absolutize_preserve_symlink(&p);
            let ver = probe_version(&abs, &["--version"]);
            return CompilerInfo {
                status: "available".to_string(),
                binary: Some(abs.to_string_lossy().into_owned()),
                version: Some(ver),
                backend: Some("release".to_string()),
                flags,
                reason: None,
            };
        }
        return CompilerInfo {
            status: "skipped".to_string(),
            binary: None,
            version: None,
            backend: None,
            flags,
            reason: Some(format!("specified blood binary not found: {}", spec)),
        };
    }

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(env_bin) = env::var("BLOOD_BIN") {
        if !env_bin.trim().is_empty() {
            candidates.push(PathBuf::from(env_bin));
        }
    }
    if let Some(p) = find_on_path("blood") {
        candidates.push(p);
    }
    if let Ok(home) = env::var("HOME") {
        candidates.push(PathBuf::from(home).join(".blood").join("bin").join("blood"));
    }

    for cand in candidates {
        if is_executable_file(&cand) {
            let abs = absolutize_preserve_symlink(&cand);
            let ver = probe_version(&abs, &["--version"]);
            return CompilerInfo {
                status: "available".to_string(),
                binary: Some(abs.to_string_lossy().into_owned()),
                version: Some(ver),
                backend: Some("release".to_string()),
                flags,
                reason: None,
            };
        }
    }

    CompilerInfo {
        status: "skipped".to_string(),
        binary: None,
        version: None,
        backend: None,
        flags,
        reason: Some(
            "anomalyco/blood compiler not found on PATH or ~/.blood/bin/blood".to_string(),
        ),
    }
}

fn workload_category(name: &str) -> &'static str {
    match name {
        "sum_loop" | "fib_rec" | "branch_heavy" | "func_calls" => "compute",
        "mem_copy" | "sieve" | "string_proc" => "memory",
        "alloc_bench" => "allocation",
        "vec_fma" => "simd",
        _ => "general",
    }
}

fn discover_workloads(
    dir: &Path,
    filter: Option<&[String]>,
) -> Result<Vec<WorkloadSources>, String> {
    if !dir.is_dir() {
        return Err(format!("workloads directory does not exist: {}", dir.display()));
    }
    let mut names = BTreeSet::new();
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed to read workloads dir {}: {}", dir.display(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("failed to inspect dir entry: {}", e))?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("ichor") {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let rs_path = dir.join(format!("{}.rs", stem));
                if rs_path.is_file() {
                    names.insert(stem.to_string());
                }
            }
        }
    }

    let selected: Vec<String> = match filter {
        Some(wanted) => {
            let mut out = Vec::new();
            for w in wanted {
                if !names.contains(w) {
                    return Err(format!(
                        "requested workload '{}' not found as paired .ichor/.rs in {}",
                        w,
                        dir.display()
                    ));
                }
                out.push(w.clone());
            }
            out
        }
        None => names.into_iter().collect(),
    };

    if selected.is_empty() {
        return Err(format!(
            "no paired .ichor/.rs workloads discovered in {}",
            dir.display()
        ));
    }

    Ok(selected
        .into_iter()
        .map(|name| {
            let ichor_src = dir.join(format!("{}.ichor", name));
            let rust_src = dir.join(format!("{}.rs", name));
            let blood_cand = dir.join(format!("{}.blood", name));
            let blood_src = if blood_cand.is_file() {
                Some(blood_cand)
            } else {
                None
            };
            WorkloadSources {
                category: workload_category(&name).to_string(),
                name,
                ichor_src,
                rust_src,
                blood_src,
            }
        })
        .collect())
}

pub fn generate_abba_indices(num_targets: usize, samples_per_target: usize) -> Vec<usize> {
    if num_targets == 0 || samples_per_target == 0 {
        return Vec::new();
    }
    let mut schedule = Vec::with_capacity(num_targets * samples_per_target);
    for round in 0..samples_per_target {
        if round % 2 == 0 {
            for idx in 0..num_targets {
                schedule.push(idx);
            }
        } else {
            for idx in (0..num_targets).rev() {
                schedule.push(idx);
            }
        }
    }
    schedule
}

pub fn build_pinned_command_args(
    bin: &Path,
    cpu_core: Option<usize>,
    target_os: &str,
    taskset_path: Option<&Path>,
) -> (Vec<String>, bool, Option<String>) {
    let bin_str = bin.to_string_lossy().into_owned();
    let core = match cpu_core {
        Some(c) => c,
        None => return (vec![bin_str], false, None),
    };
    if target_os != "linux" {
        return (
            vec![bin_str],
            false,
            Some(format!(
                "CPU pinning via taskset is only supported on Linux (detected platform: {}); falling back without taskset.",
                target_os
            )),
        );
    }
    match taskset_path {
        Some(ts) => (
            vec![
                ts.to_string_lossy().into_owned(),
                "-c".to_string(),
                core.to_string(),
                bin_str,
            ],
            true,
            None,
        ),
        None => (
            vec![bin_str],
            false,
            Some("taskset binary not found in PATH; falling back without CPU pinning.".to_string()),
        ),
    }
}

fn resolve_taskset_pinning(
    cpu_core: Option<usize>,
    disable_taskset: bool,
) -> (Option<(PathBuf, usize)>, Option<String>) {
    if disable_taskset {
        return (None, None);
    }
    let core = match cpu_core {
        Some(c) => c,
        None => return (None, None),
    };
    let taskset_bin = if env::consts::OS == "linux" {
        find_on_path("taskset")
    } else {
        None
    };
    let (_, used, warning) = build_pinned_command_args(
        Path::new("true"),
        Some(core),
        env::consts::OS,
        taskset_bin.as_deref(),
    );
    if used {
        (taskset_bin.map(|p| (p, core)), None)
    } else {
        (None, warning)
    }
}

fn execute_binary_with_retry(
    bin: &Path,
    taskset: Option<(&Path, usize)>,
) -> Result<(Output, f64), String> {
    const MAX_ATTEMPTS: usize = 40;
    for attempt in 0..MAX_ATTEMPTS {
        let mut cmd = if let Some((ts_bin, core)) = taskset {
            let mut c = Command::new(ts_bin);
            c.arg("-c").arg(core.to_string()).arg(bin);
            c
        } else {
            Command::new(bin)
        };
        let start = Instant::now();
        match cmd.output() {
            Ok(out) => {
                let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
                return Ok((out, elapsed_ms));
            }
            Err(err)
                if (err.kind() == io::ErrorKind::ExecutableFileBusy
                    || err.raw_os_error() == Some(26))
                    && attempt + 1 < MAX_ATTEMPTS =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(err) => {
                return Err(format!("failed to execute {}: {}", bin.display(), err));
            }
        }
    }
    Err(format!("exhausted ETXTBSY retries executing {}", bin.display()))
}

fn compile_rust(rustc_bin: &Path, src: &Path, out_bin: &Path) -> Result<f64, String> {
    let start = Instant::now();
    let out = Command::new(rustc_bin)
        .args(RUST_BASELINE_FLAGS)
        .arg(src)
        .arg("-o")
        .arg(out_bin)
        .output()
        .map_err(|e| format!("failed to spawn rustc: {}", e))?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    if !out.status.success() {
        return Err(format!(
            "rustc compilation failed for {}: {}",
            src.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(elapsed_ms)
}

fn compile_ichor(
    ichor_bin: &Path,
    flags: &[String],
    src: &Path,
    out_bin: &Path,
) -> Result<f64, String> {
    let start = Instant::now();
    let mut cmd = Command::new(ichor_bin);
    cmd.arg("build").arg(src);
    for f in flags {
        cmd.arg(f);
    }
    cmd.arg("-o").arg(out_bin);
    let out = cmd
        .output()
        .map_err(|e| format!("failed to spawn ichor: {}", e))?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    if !out.status.success() {
        return Err(format!(
            "ichor compilation failed for {}: {}",
            src.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(elapsed_ms)
}

fn compile_blood(
    blood_bin: &Path,
    src: &Path,
    out_bin: &Path,
    work_dir: &Path,
) -> Result<f64, String> {
    let stage_dir = work_dir.join("blood_stage");
    let pkg_dir = stage_dir.join("pkg");
    let db_dir = stage_dir.join("db");
    let cache_dir = stage_dir.join("cache");
    fs::create_dir_all(&pkg_dir)
        .map_err(|e| format!("failed to create blood staging dir: {}", e))?;
    fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("failed to create blood cache dir: {}", e))?;
    fs::write(
        pkg_dir.join("package.blood"),
        "Package {\n    name: \"bench\"\n    version: \"0.1.0\"\n    entry: \"bench.main\"\n}\n",
    )
    .map_err(|e| format!("failed to write package.blood: {}", e))?;
    fs::copy(src, pkg_dir.join("main.blood"))
        .map_err(|e| format!("failed to copy blood source: {}", e))?;

    let start = Instant::now();
    let out = Command::new(blood_bin)
        .arg("--db")
        .arg(&db_dir)
        .arg("build")
        .arg("--release")
        .arg("-o")
        .arg(out_bin)
        .current_dir(&pkg_dir)
        .env("BLOOD_TOOLCHAIN_AUTO", "0")
        .env("BLOOD_CACHE_DIR", &cache_dir)
        .output()
        .map_err(|e| format!("failed to spawn blood: {}", e))?;
    let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
    let _ = fs::remove_dir_all(&stage_dir);

    if !out.status.success() {
        return Err(format!(
            "blood compilation failed for {}: {}",
            src.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(elapsed_ms)
}

fn time_targets_abba(
    targets: &[(&str, PathBuf, f64)],
    warmup: usize,
    samples: usize,
    taskset: Option<(&Path, usize)>,
) -> Result<Vec<RuntimeStats>, String> {
    if targets.is_empty() {
        return Ok(Vec::new());
    }
    if samples == 0 {
        return Err("samples must be >= 1".to_string());
    }

    // Interleaved warmup rounds across all targets
    for _ in 0..warmup {
        for (lang, bin, _) in targets {
            let (out, _) = execute_binary_with_retry(bin, taskset)?;
            if !out.status.success() {
                return Err(format!(
                    "warmup execution failed for target '{}' ({})",
                    lang,
                    bin.display()
                ));
            }
        }
    }

    // ABBA alternating timed execution schedule
    let schedule = generate_abba_indices(targets.len(), samples);
    let mut per_target_timings: Vec<Vec<f64>> = vec![Vec::with_capacity(samples); targets.len()];
    for idx in schedule {
        let (lang, ref bin, _) = targets[idx];
        let (out, elapsed_ms) = execute_binary_with_retry(bin, taskset)?;
        if !out.status.success() {
            return Err(format!(
                "timed execution failed for target '{}' ({})",
                lang,
                bin.display()
            ));
        }
        per_target_timings[idx].push(elapsed_ms);
    }

    let mut stats_out = Vec::with_capacity(targets.len());
    for timings in &per_target_timings {
        let stats = compute_runtime_stats(timings)
            .ok_or_else(|| "samples must be >= 1".to_string())?;
        stats_out.push(stats);
    }
    Ok(stats_out)
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, String> {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!(
            "ichor_bench_{}_{}_{}",
            prefix,
            std::process::id(),
            seq
        ));
        fs::create_dir_all(&path)
            .map_err(|e| format!("failed to create temp dir {}: {}", path.display(), e))?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub fn run_benchmarks(config: &RunConfig) -> Result<BenchmarkReport, String> {
    if config.samples == 0 {
        return Err("--samples must be at least 1".to_string());
    }

    let workloads = discover_workloads(
        &config.workloads_dir,
        config.workload_filter.as_deref(),
    )?;

    let host = collect_host_info();
    let git_commit = detect_git_commit(Some(&config.workloads_dir));
    let timestamp_utc = current_timestamp_utc();

    let ichor_compiler =
        detect_ichor_compiler(config.ichor_bin.as_deref(), &config.ichor_backend)?;
    let rust_compiler = detect_rust_compiler(config.rustc_bin.as_deref());
    let blood_compiler = detect_blood_compiler(config.blood_bin.as_deref());

    if config.require_blood {
        if blood_compiler.binary.is_none() {
            return Err(format!(
                "--require-blood was specified, but Blood compiler is unavailable: {}",
                blood_compiler
                    .reason
                    .as_deref()
                    .unwrap_or("blood binary not found")
            ));
        }
        for wl in &workloads {
            if wl.blood_src.is_none() {
                return Err(format!(
                    "--require-blood was specified, but workload '{}' is missing {}.blood in {}",
                    wl.name,
                    wl.name,
                    config.workloads_dir.display()
                ));
            }
        }
    }

    let (taskset_cfg, pin_warning) =
        resolve_taskset_pinning(config.cpu_core, config.disable_taskset);
    if let Some(ref warn) = pin_warning {
        eprintln!("WARNING: {}", warn);
    }
    let taskset_ref = taskset_cfg.as_ref().map(|(p, c)| (p.as_path(), *c));

    let tmp_guard = TempDirGuard::new("suite")?;
    let mut workload_reports = Vec::with_capacity(workloads.len());
    let mut rust_ratios = Vec::new();
    let mut blood_ratios = Vec::new();
    let mut parity_verified_count = 0usize;

    for wl in &workloads {
        let wl_dir = tmp_guard.path.join(&wl.name);
        fs::create_dir_all(&wl_dir)
            .map_err(|e| format!("failed to create workload temp dir: {}", e))?;

        // Phase 1: Compile all available targets and verify deterministic stdout parity BEFORE timing.
        let mut compiled_bins: Vec<(&str, PathBuf, f64)> = Vec::new();

        let mut rust_res = if let Some(ref rustc_bin) = rust_compiler.binary {
            let out_bin = wl_dir.join(format!("{}_rust", wl.name));
            {
                let compile_ms = compile_rust(Path::new(rustc_bin), &wl.rust_src, &out_bin)?;
                compiled_bins.push(("rust", out_bin, compile_ms));
                TargetResult {
                    status: "pending".to_string(),
                    reason: None,
                    compile_ms: Some(compile_ms),
                    runtime: None,
                    stdout: None,
                }
            }
        } else {
            TargetResult {
                status: "skipped".to_string(),
                reason: rust_compiler.reason.clone(),
                compile_ms: None,
                runtime: None,
                stdout: None,
            }
        };

        let mut ichor_res = if let Some(ref ichor_bin) = ichor_compiler.binary {
            let out_bin = wl_dir.join(format!("{}_ichor", wl.name));
            {
                let compile_ms = compile_ichor(
                Path::new(ichor_bin),
                &ichor_compiler.flags,
                &wl.ichor_src,
                &out_bin,
            )?;
                compiled_bins.push(("ichor", out_bin, compile_ms));
                TargetResult {
                    status: "pending".to_string(),
                    reason: None,
                    compile_ms: Some(compile_ms),
                    runtime: None,
                    stdout: None,
                }
            }
        } else {
            TargetResult {
                status: "skipped".to_string(),
                reason: ichor_compiler.reason.clone(),
                compile_ms: None,
                runtime: None,
                stdout: None,
            }
        };

        let mut blood_res = match (&blood_compiler.binary, &wl.blood_src) {
            (Some(blood_bin), Some(blood_src)) => {
                let out_bin = wl_dir.join(format!("{}_blood", wl.name));
                {
                    let compile_ms = compile_blood(Path::new(blood_bin), blood_src, &out_bin, &wl_dir)?;
                    compiled_bins.push(("blood", out_bin, compile_ms));
                    TargetResult {
                        status: "pending".to_string(),
                        reason: None,
                        compile_ms: Some(compile_ms),
                        runtime: None,
                        stdout: None,
                    }
                }
            }
            (None, _) => TargetResult {
                status: "skipped".to_string(),
                reason: blood_compiler.reason.clone(),
                compile_ms: None,
                runtime: None,
                stdout: None,
            },
            (Some(_), None) => TargetResult {
                status: "skipped".to_string(),
                reason: Some(format!("no {}.blood source file found", wl.name)),
                compile_ms: None,
                runtime: None,
                stdout: None,
            },
        };

        // Parity check pass BEFORE recording any timing samples.
        let mut reference_stdout: Option<(String, String)> = None; // (lang, stdout)
        let mut verified_stdouts: Vec<String> = Vec::with_capacity(compiled_bins.len());
        for (lang, bin, _) in &compiled_bins {
            let (out, _) = execute_binary_with_retry(bin, taskset_ref)?;
            if !out.status.success() {
                return Err(format!(
                    "parity check failed: workload '{}' target '{}' exited with {:?}",
                    wl.name,
                    lang,
                    out.status.code()
                ));
            }
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if let Some((ref ref_lang, ref ref_out)) = reference_stdout {
                if stdout != *ref_out {
                    return Err(format!(
                        "stdout checksum parity mismatch on workload '{}': {} produced {:?} (fnv1a={}) != {} produced {:?} (fnv1a={})",
                        wl.name,
                        lang,
                        stdout,
                        fnv1a_64_hex(stdout.as_bytes()),
                        ref_lang,
                        ref_out,
                        fnv1a_64_hex(ref_out.as_bytes())
                    ));
                }
            } else {
                reference_stdout = Some((lang.to_string(), stdout.clone()));
            }
            verified_stdouts.push(stdout);
        }

        let (parity_verified, verified_stdout, stdout_checksum) = match reference_stdout {
            Some((_, out)) => {
                let chk = fnv1a_64_hex(out.as_bytes());
                parity_verified_count += 1;
                (true, Some(out), Some(chk))
            }
            None => (false, None, None),
        };

        // Phase 2: Interleaved warmup + ABBA monotonic-clock timed samples with optional taskset pinning.
        let all_stats = time_targets_abba(&compiled_bins, config.warmup, config.samples, taskset_ref)?;
        for (((lang, _, compile_ms), stats), stdout) in compiled_bins
            .iter()
            .zip(all_stats)
            .zip(verified_stdouts)
        {
            let target = TargetResult {
                status: "ok".to_string(),
                reason: None,
                compile_ms: Some(*compile_ms),
                runtime: Some(stats),
                stdout: Some(stdout),
            };
            match *lang {
                "rust" => rust_res = target,
                "ichor" => ichor_res = target,
                "blood" => blood_res = target,
                _ => {}
            }
        }

        let ichor_med = ichor_res.runtime.as_ref().map(|r| r.median_ms);
        let rust_med = rust_res.runtime.as_ref().map(|r| r.median_ms);
        let blood_med = blood_res.runtime.as_ref().map(|r| r.median_ms);

        let ichor_vs_rust = match (ichor_med, rust_med) {
            (Some(i), Some(r)) => safe_ratio(i, r),
            _ => None,
        };
        let rust_over_ichor_speedup = match (rust_med, ichor_med) {
            (Some(r), Some(i)) => safe_ratio(r, i),
            _ => None,
        };
        let ichor_vs_blood = match (ichor_med, blood_med) {
            (Some(i), Some(b)) => safe_ratio(i, b),
            _ => None,
        };
        let blood_over_ichor_speedup = match (blood_med, ichor_med) {
            (Some(b), Some(i)) => safe_ratio(b, i),
            _ => None,
        };

        if let Some(r) = ichor_vs_rust {
            rust_ratios.push(r);
        }
        if let Some(r) = ichor_vs_blood {
            blood_ratios.push(r);
        }

        workload_reports.push(WorkloadReport {
            name: wl.name.clone(),
            category: wl.category.clone(),
            parity_verified,
            verified_stdout,
            stdout_checksum_fnv1a64: stdout_checksum,
            ichor: ichor_res,
            rust: rust_res,
            blood: blood_res,
            ratios: WorkloadRatios {
                ichor_vs_rust,
                rust_over_ichor_speedup,
                ichor_vs_blood,
                blood_over_ichor_speedup,
            },
        });
    }

    let geomean_ichor_vs_rust = geometric_mean(&rust_ratios);
    let geomean_speedup_vs_rust = geomean_ichor_vs_rust.and_then(|g| safe_ratio(1.0, g));
    let geomean_ichor_vs_blood = geometric_mean(&blood_ratios);
    let geomean_speedup_vs_blood = geomean_ichor_vs_blood.and_then(|g| safe_ratio(1.0, g));

    Ok(BenchmarkReport {
        schema_version: SCHEMA_VERSION.to_string(),
        timestamp_utc,
        git_commit,
        host,
        ichor_compiler,
        rust_compiler,
        blood_compiler,
        warmup: config.warmup,
        samples: config.samples,
        workloads_dir: config.workloads_dir.to_string_lossy().into_owned(),
        workloads: workload_reports,
        summary: SummaryReport {
            workloads_total: workloads.len(),
            workloads_parity_verified: parity_verified_count,
            geomean_ichor_vs_rust,
            geomean_speedup_vs_rust,
            geomean_ichor_vs_blood,
            geomean_speedup_vs_blood,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_abba_indices_two_and_three_targets() {
        // 2 targets, 2 samples => A, B, B, A
        assert_eq!(generate_abba_indices(2, 2), vec![0, 1, 1, 0]);
        // 2 targets, 3 samples => A, B, B, A, A, B
        assert_eq!(generate_abba_indices(2, 3), vec![0, 1, 1, 0, 0, 1]);
        // 3 targets, 2 samples => A, B, C, C, B, A
        assert_eq!(generate_abba_indices(3, 2), vec![0, 1, 2, 2, 1, 0]);
        // Single target => [0, 0, 0]
        assert_eq!(generate_abba_indices(1, 3), vec![0, 0, 0]);
    }

    #[test]
    fn test_build_pinned_command_args_linux_and_non_linux_fallback() {
        let bin = Path::new("/tmp/bench_bin");
        let ts = Path::new("/usr/bin/taskset");

        let (args, used, warn) = build_pinned_command_args(bin, Some(0), "linux", Some(ts));
        assert!(used);
        assert!(warn.is_none());
        assert_eq!(args, vec!["/usr/bin/taskset", "-c", "0", "/tmp/bench_bin"]);

        let (args_mac, used_mac, warn_mac) =
            build_pinned_command_args(bin, Some(0), "macos", Some(ts));
        assert!(!used_mac);
        assert!(warn_mac.as_deref().unwrap_or("").contains("Linux"));
        assert_eq!(args_mac, vec!["/tmp/bench_bin"]);

        let (args_missing, used_missing, warn_missing) =
            build_pinned_command_args(bin, Some(0), "linux", None);
        assert!(!used_missing);
        assert!(warn_missing.as_deref().unwrap_or("").contains("taskset"));
        assert_eq!(args_missing, vec!["/tmp/bench_bin"]);

        let (args_none, used_none, warn_none) =
            build_pinned_command_args(bin, None, "linux", Some(ts));
        assert!(!used_none);
        assert!(warn_none.is_none());
        assert_eq!(args_none, vec!["/tmp/bench_bin"]);
    }
}
