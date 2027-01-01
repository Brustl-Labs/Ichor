use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;

use ichor_bench_runner::compare::{compare_reports, load_report_json};
use ichor_bench_runner::runner::{resolve_default_workloads_dir, run_benchmarks, RunConfig};

fn print_help() {
    println!(
        "\
ichor-bench-runner — Self-contained Rust runtime benchmark runner for Ichor vs Rust and Blood

USAGE:
    ichor-bench-runner [run] [OPTIONS]
    ichor-bench-runner compare --baseline <BASE.json> --current <CUR.json> [OPTIONS]

RUN OPTIONS:
    --workloads-dir <DIR>       Directory containing paired .ichor/.rs/.blood files
                                (default: benchmarks/workloads)
    --workloads <A,B,...>       Comma-separated subset of workloads to execute
    --warmup <N>                Warmup iterations per target per session (default: 5)
    --samples <N>               Timed iterations per target per session (default: 30)
    --sessions <N>              Independent benchmark sessions to reduce drift (default: 1)
    --ichor-bin <PATH|none>     Path to ichor binary (auto-detected if omitted)
    --ichor-backend <BACKEND>   Ichor backend: llvm|c|native|cranelift (default: llvm)
    --rustc-bin <PATH>          Path to rustc binary (default: rustc on PATH)
    --blood-bin <PATH|none>     Path to anomalyco/blood binary (auto-detected if omitted)
    --require-blood             Fail if Blood compiler or any .blood workload is missing
    --no-normalize-strip        Do not strip-normalize compiled binaries before inspection/timing
    --strict-binary-parity      Fail if compared binaries violate apples-to-apples build conditions
    --cpu-core <N>              CPU core for Linux taskset -c pinning (default: 0)
    --no-taskset                Disable Linux taskset CPU pinning
    --output-json <PATH>        Write versioned JSON report to PATH
    --update-baseline <PATH>    Write/update saved baseline JSON at PATH
    --markdown-summary <PATH>   Write Markdown summary table to PATH
    --baseline <PATH>           Compare current run against saved baseline JSON
    --threshold-pct <PCT>       Max allowed geomean ratio regression % (default: 10.0)
    --workload-threshold-pct <PCT>
                                Max allowed per-workload ratio regression % (default: threshold-pct)
    --noise-margin-pct <PCT>    Extra noise margin % for shared CI runners (default: 5.0)
    --fail-on-regression        Exit non-zero if baseline comparison regresses
    -h, --help                  Show this help message

COMPARE OPTIONS:
    --baseline <PATH>           Saved baseline JSON report (required)
    --current <PATH>            Current JSON report to check (required)
    --threshold-pct <PCT>       Max allowed geomean ratio regression % (default: 10.0)
    --noise-margin-pct <PCT>    Extra noise margin % (default: 5.0)
    --markdown-summary <PATH>   Write Markdown comparison summary to PATH
"
    );
}

fn next_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {}", flag))
}

fn parse_usize(val: &str, flag: &str) -> Result<usize, String> {
    val.parse::<usize>()
        .map_err(|_| format!("invalid integer '{}' for {}", val, flag))
}

fn parse_f64(val: &str, flag: &str) -> Result<f64, String> {
    val.parse::<f64>()
        .map_err(|_| format!("invalid float '{}' for {}", val, flag))
}

fn write_parent_and_file(path: &PathBuf, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create dir {}: {}", parent.display(), e))?;
        }
    }
    fs::write(path, content)
        .map_err(|e| format!("failed to write {}: {}", path.display(), e))
}

fn cmd_compare(args: &[String]) -> Result<ExitCode, String> {
    let mut baseline_path: Option<PathBuf> = None;
    let mut current_path: Option<PathBuf> = None;
    let mut threshold_pct: f64 = 10.0;
    let mut workload_threshold_pct: Option<f64> = None;
    let mut noise_margin_pct: f64 = 5.0;
    let mut markdown_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(ExitCode::SUCCESS);
            }
            "--baseline" => {
                baseline_path = Some(PathBuf::from(next_arg(args, &mut i, "--baseline")?));
            }
            "--current" => {
                current_path = Some(PathBuf::from(next_arg(args, &mut i, "--current")?));
            }
            "--threshold-pct" => {
                let v = next_arg(args, &mut i, "--threshold-pct")?;
                threshold_pct = parse_f64(&v, "--threshold-pct")?;
            }
            "--workload-threshold-pct" => {
                let v = next_arg(args, &mut i, "--workload-threshold-pct")?;
                workload_threshold_pct = Some(parse_f64(&v, "--workload-threshold-pct")?);
            }
            "--noise-margin-pct" => {
                let v = next_arg(args, &mut i, "--noise-margin-pct")?;
                noise_margin_pct = parse_f64(&v, "--noise-margin-pct")?;
            }
            "--markdown-summary" => {
                markdown_path = Some(PathBuf::from(next_arg(
                    args,
                    &mut i,
                    "--markdown-summary",
                )?));
            }
            other => return Err(format!("unknown argument for compare: {}", other)),
        }
        i += 1;
    }

    let baseline_path = baseline_path.ok_or_else(|| "compare requires --baseline <PATH>".to_string())?;
    let current_path = current_path.ok_or_else(|| "compare requires --current <PATH>".to_string())?;

    let base_json = load_report_json(&baseline_path)?;
    let cur_json = load_report_json(&current_path)?;
    let result = compare_reports(
        &base_json,
        &cur_json,
        threshold_pct,
        noise_margin_pct,
        workload_threshold_pct,
    )?;
    print!("{}", result.render_text());

    if let Some(md_path) = markdown_path {
        write_parent_and_file(&md_path, &result.render_markdown())?;
    }

    if result.passed {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::from(1))
    }
}

fn cmd_run(args: &[String]) -> Result<ExitCode, String> {
    let mut workloads_dir = resolve_default_workloads_dir();
    let mut workload_filter: Option<Vec<String>> = None;
    let mut warmup: usize = 5;
    let mut samples: usize = 30;
    let mut sessions: usize = 1;
    let mut ichor_bin: Option<String> = None;
    let mut ichor_backend = "llvm".to_string();
    let mut rustc_bin: Option<String> = None;
    let mut blood_bin: Option<String> = None;
    let mut require_blood = false;
    let mut normalize_strip = true;
    let mut strict_binary_parity = false;
    let mut cpu_core: Option<usize> = Some(0);
    let mut disable_taskset = false;
    let mut output_json: Option<PathBuf> = None;
    let mut update_baseline: Option<PathBuf> = None;
    let mut markdown_summary: Option<PathBuf> = None;
    let mut baseline_path: Option<PathBuf> = None;
    let mut threshold_pct: f64 = 10.0;
    let mut workload_threshold_pct: Option<f64> = None;
    let mut noise_margin_pct: f64 = 5.0;
    let mut fail_on_regression = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(ExitCode::SUCCESS);
            }
            "--workloads-dir" => {
                workloads_dir = PathBuf::from(next_arg(args, &mut i, "--workloads-dir")?);
            }
            "--workloads" => {
                let raw = next_arg(args, &mut i, "--workloads")?;
                let list: Vec<String> = raw
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                workload_filter = Some(list);
            }
            "--warmup" => {
                let v = next_arg(args, &mut i, "--warmup")?;
                warmup = parse_usize(&v, "--warmup")?;
            }
            "--samples" => {
                let v = next_arg(args, &mut i, "--samples")?;
                samples = parse_usize(&v, "--samples")?;
            }
            "--sessions" => {
                let v = next_arg(args, &mut i, "--sessions")?;
                sessions = parse_usize(&v, "--sessions")?;
            }
            "--no-normalize-strip" => {
                normalize_strip = false;
            }
            "--strict-binary-parity" => {
                strict_binary_parity = true;
            }
            "--ichor-bin" => {
                ichor_bin = Some(next_arg(args, &mut i, "--ichor-bin")?);
            }
            "--ichor-backend" => {
                ichor_backend = next_arg(args, &mut i, "--ichor-backend")?;
            }
            "--rustc-bin" => {
                rustc_bin = Some(next_arg(args, &mut i, "--rustc-bin")?);
            }
            "--blood-bin" => {
                blood_bin = Some(next_arg(args, &mut i, "--blood-bin")?);
            }
            "--require-blood" => {
                require_blood = true;
            }
            "--cpu-core" => {
                let v = next_arg(args, &mut i, "--cpu-core")?;
                cpu_core = Some(parse_usize(&v, "--cpu-core")?);
            }
            "--no-taskset" => {
                disable_taskset = true;
            }
            "--output-json" => {
                output_json = Some(PathBuf::from(next_arg(args, &mut i, "--output-json")?));
            }
            "--update-baseline" => {
                update_baseline = Some(PathBuf::from(next_arg(
                    args,
                    &mut i,
                    "--update-baseline",
                )?));
            }
            "--markdown-summary" => {
                markdown_summary = Some(PathBuf::from(next_arg(
                    args,
                    &mut i,
                    "--markdown-summary",
                )?));
            }
            "--baseline" => {
                baseline_path = Some(PathBuf::from(next_arg(args, &mut i, "--baseline")?));
            }
            "--threshold-pct" => {
                let v = next_arg(args, &mut i, "--threshold-pct")?;
                threshold_pct = parse_f64(&v, "--threshold-pct")?;
            }
            "--workload-threshold-pct" => {
                let v = next_arg(args, &mut i, "--workload-threshold-pct")?;
                workload_threshold_pct = Some(parse_f64(&v, "--workload-threshold-pct")?);
            }
            "--noise-margin-pct" => {
                let v = next_arg(args, &mut i, "--noise-margin-pct")?;
                noise_margin_pct = parse_f64(&v, "--noise-margin-pct")?;
            }
            "--fail-on-regression" => {
                fail_on_regression = true;
            }
            other => return Err(format!("unknown argument: {}", other)),
        }
        i += 1;
    }

    let config = RunConfig {
        workloads_dir,
        workload_filter,
        warmup,
        samples,
        sessions,
        ichor_bin,
        ichor_backend,
        rustc_bin,
        blood_bin,
        require_blood,
        cpu_core,
        disable_taskset,
        normalize_strip,
        strict_binary_parity,
    };

    let report = run_benchmarks(&config)?;
    print!("{}", report.render_table());

    let report_json = report.to_json();
    let json_text = report_json.to_pretty_string();
    if let Some(ref out_path) = output_json {
        write_parent_and_file(out_path, &json_text)?;
        println!("Wrote JSON report to {}", out_path.display());
    }
    if let Some(ref base_out) = update_baseline {
        write_parent_and_file(base_out, &json_text)?;
        println!("Updated baseline JSON at {}", base_out.display());
    }

    let mut md_content = report.render_markdown();
    let mut exit_code = ExitCode::SUCCESS;

    if let Some(ref base_path) = baseline_path {
        let base_json = load_report_json(base_path)?;
        let cmp = compare_reports(
            &base_json,
            &report_json,
            threshold_pct,
            noise_margin_pct,
            workload_threshold_pct,
        )?;
        println!();
        print!("{}", cmp.render_text());
        md_content.push_str(&cmp.render_markdown());
        if !cmp.passed && fail_on_regression {
            exit_code = ExitCode::from(1);
        }
    }

    if let Some(ref md_path) = markdown_summary {
        write_parent_and_file(md_path, &md_content)?;
    }

    Ok(exit_code)
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(|s| s.as_str()) {
        Some("compare") => cmd_compare(&args[1..]),
        Some("run") => cmd_run(&args[1..]),
        Some("-h") | Some("--help") => {
            print_help();
            Ok(ExitCode::SUCCESS)
        }
        _ => cmd_run(&args),
    };

    match result {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {}", err);
            ExitCode::from(2)
        }
    }
}
