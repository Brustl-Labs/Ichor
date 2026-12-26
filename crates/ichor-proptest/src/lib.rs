//! Host-language property-based testing framework for the Ichor compiler
//! and standard library invariants.
//!
//! Features:
//! - Deterministic PRNG (`TestRng`) with zero wall-clock or OS randomness dependence.
//! - Composable `Strategy` and `ValueTree` shrinking combinators.
//! - Tracked regression seed replay and persistence in `tests/property_seeds/`.
//! - Bounded-depth generators for `.ichor` tokens, valid/invalid ASTs, typed
//!   programs, ownership/borrow scenarios, and standard library collection operations.

pub mod compiled_harness;
pub mod generators;
pub mod pretty;
pub mod prng;
pub mod runner;
pub mod seeds;
pub mod strategy;

pub use compiled_harness::{CompiledIchorDriver, ICHOR_STDIN_READER};

pub use pretty::{ast_structurally_eq, pretty_print_program};
pub use prng::{deterministic_test_seed, format_seed, parse_seed, TestRng};
pub use runner::{check_property, PropConfig, PropFailure, PropRunSummary, PropRunner};
pub use seeds::{default_seed_dir, load_regression_seeds, persist_regression_seed, seed_file_path};
pub use strategy::{
    bool_strategy, i64_range, usize_range, vec, CandidateTree, Just, Strategy, Tuple2, Tuple3,
    ValueTree,
};
