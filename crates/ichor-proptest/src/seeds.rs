//! Tracked regression seed persistence and configuration loader.
//!
//! Seeds are stored in `<workspace>/tests/property_seeds/<test_name>.seeds`,
//! one hex seed per line (`0x0123456789abcdef`), with optional `#` comments.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::prng::{format_seed, parse_seed};

/// Configuration defaults parsed from `tests/property_seeds/proptest.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileConfig {
    pub default_cases: usize,
    pub max_shrink_iters: usize,
}

impl Default for FileConfig {
    fn default() -> Self {
        Self {
            default_cases: 64,
            max_shrink_iters: 256,
        }
    }
}

/// Resolves the workspace root directory containing `tests/property_seeds`.
pub fn default_seed_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("ICHOR_PROPTEST_SEED_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    // `CARGO_MANIFEST_DIR` is `<workspace>/crates/ichor-proptest` during cargo test.
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace_root) = manifest_dir.parent().and_then(Path::parent) {
        return workspace_root.join("tests").join("property_seeds");
    }
    PathBuf::from("tests/property_seeds")
}

/// Loads `proptest.toml` from `seed_dir` if present (simple zero-dependency parser).
pub fn load_file_config(seed_dir: &Path) -> FileConfig {
    let mut cfg = FileConfig::default();
    let path = seed_dir.join("proptest.toml");
    let Ok(contents) = fs::read_to_string(&path) else {
        return cfg;
    };
    for raw_line in contents.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "default_cases" => {
                if let Ok(n) = val.parse::<usize>() {
                    if n > 0 {
                        cfg.default_cases = n;
                    }
                }
            }
            "max_shrink_iters" => {
                if let Ok(n) = val.parse::<usize>() {
                    cfg.max_shrink_iters = n;
                }
            }
            _ => {}
        }
    }
    cfg
}

/// Sanitizes a property test name into a portable filename `<name>.seeds`.
pub fn seed_file_path(seed_dir: &Path, test_name: &str) -> PathBuf {
    let sanitized: String = test_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    seed_dir.join(format!("{}.seeds", sanitized))
}

/// Loads all valid regression seeds for `test_name` in deterministic file order.
pub fn load_regression_seeds(seed_dir: &Path, test_name: &str) -> Result<Vec<u64>, String> {
    let path = seed_file_path(seed_dir, test_name);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let contents = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read seed file `{}`: {}", path.display(), e))?;

    let mut seeds = Vec::new();
    for (idx, raw_line) in contents.lines().enumerate() {
        let code = raw_line.split('#').next().unwrap_or("").trim();
        if code.is_empty() {
            continue;
        }
        let seed = parse_seed(code).map_err(|e| {
            format!(
                "invalid seed on line {} of `{}`: {}",
                idx + 1,
                path.display(),
                e
            )
        })?;
        if !seeds.contains(&seed) {
            seeds.push(seed);
        }
    }
    Ok(seeds)
}

/// Persists a failing seed into `<seed_dir>/<test_name>.seeds` if not already present.
/// Returns the path of the seed file written (or already containing the seed).
pub fn persist_regression_seed(
    seed_dir: &Path,
    test_name: &str,
    seed: u64,
    counterexample_summary: &str,
) -> Result<PathBuf, String> {
    fs::create_dir_all(seed_dir).map_err(|e| {
        format!(
            "failed to create seed directory `{}`: {}",
            seed_dir.display(),
            e
        )
    })?;

    let path = seed_file_path(seed_dir, test_name);
    let existing = load_regression_seeds(seed_dir, test_name)?;
    if existing.contains(&seed) {
        return Ok(path);
    }

    let is_new = !path.exists();
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("failed to open seed file `{}`: {}", path.display(), e))?;

    if is_new {
        writeln!(
            file,
            "# Regression seeds for property test `{}`",
            test_name
        )
        .map_err(|e| format!("failed writing header to `{}`: {}", path.display(), e))?;
        writeln!(
            file,
            "# Replay locally with: ICHOR_PROPTEST_SEED=<seed> cargo test -p ichor-proptest {}",
            test_name
        )
        .map_err(|e| format!("failed writing header to `{}`: {}", path.display(), e))?;
    }

    // Keep single-line sanitized summary comment alongside the seed.
    let single_line: String = counterexample_summary
        .replace('\r', " ")
        .replace('\n', " ")
        .chars()
        .take(160)
        .collect();
    writeln!(file, "{} # {}", format_seed(seed), single_line)
        .map_err(|e| format!("failed writing seed to `{}`: {}", path.display(), e))?;

    Ok(path)
}
