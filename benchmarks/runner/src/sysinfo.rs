use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct HostInfo {
    pub os: String,
    pub arch: String,
    pub cpu_model: String,
    pub cpu_cores: usize,
    pub simd_flags: Vec<String>,
}

const TRACKED_SIMD_FLAGS: &[&str] = &[
    "sse",
    "sse2",
    "ssse3",
    "sse4_1",
    "sse4_2",
    "avx",
    "avx2",
    "fma",
    "bmi1",
    "bmi2",
    "f16c",
    "avx512f",
    "avx512dq",
    "avx512bw",
    "avx512vl",
    "neon",
    "asimd",
];

pub fn collect_host_info() -> HostInfo {
    let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let (cpu_model, simd_flags) = parse_proc_cpuinfo(&cpuinfo);
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);

    HostInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_model,
        cpu_cores,
        simd_flags,
    }
}

pub fn parse_proc_cpuinfo(content: &str) -> (String, Vec<String>) {
    let mut cpu_model = String::new();
    let mut simd_flags = Vec::new();

    for line in content.lines() {
        if cpu_model.is_empty() && line.starts_with("model name") {
            if let Some((_, val)) = line.split_once(':') {
                cpu_model = val.trim().to_string();
            }
        }
        if simd_flags.is_empty() && (line.starts_with("flags") || line.starts_with("Features")) {
            if let Some((_, val)) = line.split_once(':') {
                let raw_flags: Vec<&str> = val.split_whitespace().collect();
                for &wanted in TRACKED_SIMD_FLAGS {
                    if raw_flags.iter().any(|f| *f == wanted) {
                        simd_flags.push(wanted.to_string());
                    }
                }
            }
        }
        if !cpu_model.is_empty() && !simd_flags.is_empty() {
            break;
        }
    }

    if cpu_model.is_empty() {
        cpu_model = "unknown".to_string();
    }
    (cpu_model, simd_flags)
}

pub fn detect_git_commit(repo_dir: Option<&Path>) -> String {
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "HEAD"]);
    if let Some(dir) = repo_dir {
        cmd.current_dir(dir);
    }
    match cmd.output() {
        Ok(out) if out.status.success() => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() {
                "unknown".to_string()
            } else {
                s
            }
        }
        _ => "unknown".to_string(),
    }
}

pub fn probe_version(bin: &Path, args: &[&str]) -> String {
    match Command::new(bin).args(args).output() {
        Ok(out) => {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let text = if !stdout.trim().is_empty() {
                stdout.as_ref()
            } else {
                stderr.as_ref()
            };
            text.lines()
                .next()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| "unknown".to_string())
        }
        Err(_) => "unknown".to_string(),
    }
}

/// Format current UTC wall-clock time as ISO-8601 (`YYYY-MM-DDTHH:MM:SSZ`) without external crates.
pub fn current_timestamp_utc() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format_unix_timestamp_utc(secs)
}

pub fn format_unix_timestamp_utc(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (UTC proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        year, m, d, hour, minute, second
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_proc_cpuinfo() {
        let sample = "\
processor\t: 0
model name\t: Intel(R) Xeon(R) CPU @ 2.20GHz
flags\t\t: fpu vme de pse sse sse2 ssse3 sse4_1 sse4_2 avx avx2 fma bmi1 bmi2
";
        let (model, flags) = parse_proc_cpuinfo(sample);
        assert_eq!(model, "Intel(R) Xeon(R) CPU @ 2.20GHz");
        assert!(flags.contains(&"avx2".to_string()));
        assert!(flags.contains(&"fma".to_string()));
        assert!(!flags.contains(&"avx512f".to_string()));
    }

    #[test]
    fn test_format_unix_timestamp_utc() {
        assert_eq!(format_unix_timestamp_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_timestamp_utc(1_700_000_000),
            "2023-11-14T22:13:20Z"
        );
    }
}
