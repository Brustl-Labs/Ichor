//! Property test runner with regression seed replay, deterministic seeding,
//! automatic counterexample shrinking, and seed persistence.

use std::fmt::Debug;
use std::path::PathBuf;

use crate::prng::{deterministic_test_seed, format_seed, parse_seed, splitmix64, TestRng};
use crate::seeds::{
    default_seed_dir, load_file_config, load_regression_seeds, persist_regression_seed,
};
use crate::strategy::{Strategy, ValueTree};

/// Configuration for executing a property test.
#[derive(Debug, Clone)]
pub struct PropConfig {
    /// Number of newly generated random test cases (in addition to replayed seeds).
    pub cases: usize,
    /// Maximum number of shrinking iterations attempted after a failure.
    pub max_shrink_iters: usize,
    /// Optional explicit seed override (`ICHOR_PROPTEST_SEED`).
    /// When set, runs that exact seed first (single deterministic case if `cases == 1`,
    /// or as the base seed for the run).
    pub explicit_seed: Option<u64>,
    /// Directory containing tracked `<test_name>.seeds` files.
    pub seed_dir: PathBuf,
    /// Whether to write newly discovered failing seeds to `seed_dir`.
    pub persist_failures: bool,
}

impl PropConfig {
    /// Loads configuration from `tests/property_seeds/proptest.toml` with
    /// environment variable overrides:
    /// - `ICHOR_PROPTEST_CASES`: number of random cases (default: 64)
    /// - `ICHOR_PROPTEST_SEED`: explicit 64-bit hex/decimal seed
    /// - `ICHOR_PROPTEST_MAX_SHRINK_ITERS`: max shrink steps (default: 256)
    /// - `ICHOR_PROPTEST_PERSIST`: `1`/`true` or `0`/`false` (default: `false` in CI, `true` locally)
    /// - `ICHOR_PROPTEST_SEED_DIR`: custom seed directory path
    pub fn from_env() -> Self {
        let seed_dir = default_seed_dir();
        let file_cfg = load_file_config(&seed_dir);

        let cases = std::env::var("ICHOR_PROPTEST_CASES")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(file_cfg.default_cases);

        let max_shrink_iters = std::env::var("ICHOR_PROPTEST_MAX_SHRINK_ITERS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(file_cfg.max_shrink_iters);

        let explicit_seed = std::env::var("ICHOR_PROPTEST_SEED")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(|v| {
                parse_seed(&v).unwrap_or_else(|e| {
                    panic!("invalid ICHOR_PROPTEST_SEED environment variable: {}", e)
                })
            });

        let persist_failures = match std::env::var("ICHOR_PROPTEST_PERSIST") {
            Ok(val) => matches!(val.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"),
            Err(_) => std::env::var("CI").is_err(),
        };

        Self {
            cases,
            max_shrink_iters,
            explicit_seed,
            seed_dir,
            persist_failures,
        }
    }
}

/// Summary of a successful property run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropRunSummary {
    pub replayed_seeds: usize,
    pub generated_cases: usize,
}

/// Detailed failure report returned by [`PropRunner::run`] (before panicking in [`check_property`]).
#[derive(Debug, Clone)]
pub struct PropFailure<V> {
    pub test_name: String,
    pub seed: u64,
    pub from_regression_seed: bool,
    pub shrink_steps: usize,
    pub minimal_input: V,
    pub error: String,
    pub persisted_to: Option<PathBuf>,
}

impl<V: Debug> PropFailure<V> {
    pub fn format_report(&self) -> String {
        let origin = if self.from_regression_seed {
            "committed regression seed"
        } else {
            "generated random case"
        };
        let mut msg = format!(
            "Property test `{}` failed ({})\n\
             \x20 Seed:          {}\n\
             \x20 Shrink steps:  {}\n\
             \x20 Error:         {}\n\
             \x20 Minimal input: {:?}\n\
             \x20 Reproduce:     ICHOR_PROPTEST_SEED={} cargo test -p ichor-proptest {}",
            self.test_name,
            origin,
            format_seed(self.seed),
            self.shrink_steps,
            self.error,
            self.minimal_input,
            format_seed(self.seed),
            self.test_name,
        );
        if let Some(path) = &self.persisted_to {
            msg.push_str(&format!("\n  Persisted to:  {}", path.display()));
        }
        msg
    }
}

/// Executes a property test with replay-first regression seeds, deterministic PRNG,
/// automatic shrinking, and optional seed persistence.
pub struct PropRunner {
    config: PropConfig,
}

impl PropRunner {
    pub fn new(config: PropConfig) -> Self {
        Self { config }
    }

    pub fn from_env() -> Self {
        Self::new(PropConfig::from_env())
    }

    /// Runs `property` against `strategy`, returning `Ok(summary)` if all replayed
    /// seeds and generated cases pass, or `Err(failure)` with a shrunk counterexample.
    pub fn run<S, F>(&self, test_name: &str, strategy: &S, mut property: F) -> Result<PropRunSummary, PropFailure<S::Value>>
    where
        S: Strategy,
        F: FnMut(&S::Value) -> Result<(), String>,
    {
        // 1. If an explicit seed was provided via ICHOR_PROPTEST_SEED, run it directly first.
        if let Some(seed) = self.config.explicit_seed {
            if let Err(failure) = self.run_single_seed(test_name, strategy, seed, false, &mut property) {
                return Err(failure);
            }
            return Ok(PropRunSummary {
                replayed_seeds: 1,
                generated_cases: 0,
            });
        }

        // 2. Replay all committed regression seeds before generating fresh random cases.
        let saved_seeds = load_regression_seeds(&self.config.seed_dir, test_name)
            .unwrap_or_else(|e| panic!("failed to load regression seeds: {}", e));

        for &seed in &saved_seeds {
            if let Err(failure) = self.run_single_seed(test_name, strategy, seed, true, &mut property) {
                return Err(failure);
            }
        }

        // 3. Generate deterministic random cases derived from the test name (no wall-clock).
        let base_seed = deterministic_test_seed(test_name);
        for case_idx in 0..self.config.cases {
            let case_seed = splitmix64(base_seed.wrapping_add((case_idx as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)));
            if let Err(failure) = self.run_single_seed(test_name, strategy, case_seed, false, &mut property) {
                return Err(failure);
            }
        }

        Ok(PropRunSummary {
            replayed_seeds: saved_seeds.len(),
            generated_cases: self.config.cases,
        })
    }

    fn run_single_seed<S, F>(
        &self,
        test_name: &str,
        strategy: &S,
        seed: u64,
        from_regression_seed: bool,
        property: &mut F,
    ) -> Result<(), PropFailure<S::Value>>
    where
        S: Strategy,
        F: FnMut(&S::Value) -> Result<(), String>,
    {
        let mut rng = TestRng::from_seed(seed);
        let mut tree = strategy.new_tree(&mut rng);
        let initial = tree.current();

        let initial_err = match property(&initial) {
            Ok(()) => return Ok(()),
            Err(e) => e,
        };

        // Shrink toward minimal counterexample.
        let mut best_input = initial;
        let mut best_err = initial_err;
        let mut shrink_steps = 0usize;
        let mut budget = self.config.max_shrink_iters;

        while budget > 0 {
            budget -= 1;
            if !tree.simplify() {
                break;
            }
            let candidate = tree.current();
            match property(&candidate) {
                Err(e) => {
                    best_input = candidate;
                    best_err = e;
                    shrink_steps += 1;
                }
                Ok(()) => {
                    // Backtrack / complicate until we find a failing branch or exhaust options.
                    let mut recovered = false;
                    while budget > 0 && tree.complicate() {
                        budget -= 1;
                        let retry = tree.current();
                        if let Err(e) = property(&retry) {
                            best_input = retry;
                            best_err = e;
                            shrink_steps += 1;
                            recovered = true;
                            break;
                        }
                    }
                    if !recovered {
                        break;
                    }
                }
            }
        }

        let persisted_to = if self.config.persist_failures && !from_regression_seed {
            let summary = format!("error={}; minimal={:?}", best_err, best_input);
            persist_regression_seed(&self.config.seed_dir, test_name, seed, &summary).ok()
        } else {
            None
        };

        Err(PropFailure {
            test_name: test_name.to_string(),
            seed,
            from_regression_seed,
            shrink_steps,
            minimal_input: best_input,
            error: best_err,
            persisted_to,
        })
    }
}

/// Convenience entry point for `#[test]` functions: runs the property with
/// environment/config defaults and panics with a detailed diagnostic on failure.
pub fn check_property<S, F>(test_name: &str, strategy: &S, property: F) -> PropRunSummary
where
    S: Strategy,
    F: FnMut(&S::Value) -> Result<(), String>,
{
    let runner = PropRunner::from_env();
    match runner.run(test_name, strategy, property) {
        Ok(summary) => summary,
        Err(failure) => panic!("\n{}\n", failure.format_report()),
    }
}
