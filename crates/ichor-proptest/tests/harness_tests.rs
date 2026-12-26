//! Tests verifying the property-testing harness itself:
//! - Deterministic PRNG seeding and reproduction
//! - Automatic shrinking to minimal counterexamples
//! - Persisting failing seeds to disk and replaying them before random cases

use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_proptest::{
    i64_range, load_regression_seeds, seed_file_path, vec, PropConfig, PropRunner,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_seed_dir(label: &str) -> std::path::PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_proptest_seeds_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn shrinks_failing_i64_to_exact_threshold_and_persists_seed() {
    let seed_dir = temp_seed_dir("shrink_i64");
    let cfg = PropConfig {
        cases: 64,
        max_shrink_iters: 256,
        explicit_seed: None,
        seed_dir: seed_dir.clone(),
        persist_failures: true,
    };
    let runner = PropRunner::new(cfg.clone());
    let strategy = i64_range(0, 10_000);

    // Property that fails for any x >= 42 -> must shrink down to 42.
    let failure = runner
        .run("prop_threshold_42", &strategy, |&x| {
            if x < 42 {
                Ok(())
            } else {
                Err(format!("expected x < 42, got {}", x))
            }
        })
        .expect_err("expected property to fail");

    assert_eq!(failure.minimal_input, 42, "should shrink to minimal counterexample 42");
    assert!(!failure.from_regression_seed);
    assert!(failure.persisted_to.is_some());

    // Seed file must now exist and contain the failing seed.
    let saved = load_regression_seeds(&seed_dir, "prop_threshold_42").unwrap();
    assert_eq!(saved, vec![failure.seed]);
    assert!(seed_file_path(&seed_dir, "prop_threshold_42").exists());

    // Re-running must replay the committed regression seed immediately BEFORE random cases.
    let replay_failure = runner
        .run("prop_threshold_42", &strategy, |&x| {
            if x < 42 {
                Ok(())
            } else {
                Err(format!("expected x < 42, got {}", x))
            }
        })
        .expect_err("expected replay to fail");

    assert!(
        replay_failure.from_regression_seed,
        "second run must fail from the persisted regression seed first"
    );
    assert_eq!(replay_failure.seed, failure.seed);
    assert_eq!(replay_failure.minimal_input, 42);

    // Explicit seed reproduction must reproduce the exact same failure.
    let repro_runner = PropRunner::new(PropConfig {
        explicit_seed: Some(failure.seed),
        persist_failures: false,
        ..cfg
    });
    let repro_failure = repro_runner
        .run("prop_threshold_42", &strategy, |&x| {
            if x < 42 {
                Ok(())
            } else {
                Err(format!("expected x < 42, got {}", x))
            }
        })
        .expect_err("expected explicit seed reproduction to fail");
    assert_eq!(repro_failure.seed, failure.seed);
    assert_eq!(repro_failure.minimal_input, 42);

    let _ = std::fs::remove_dir_all(&seed_dir);
}

#[test]
fn shrinks_failing_vec_to_single_minimal_element() {
    let seed_dir = temp_seed_dir("shrink_vec");
    let runner = PropRunner::new(PropConfig {
        cases: 64,
        max_shrink_iters: 512,
        explicit_seed: None,
        seed_dir: seed_dir.clone(),
        persist_failures: false,
    });
    let strategy = vec(i64_range(0, 100), 1, 20);

    // Fails whenever any element is >= 10 -> should shrink to vec![10].
    let failure = runner
        .run("prop_vec_no_ge_10", &strategy, |v| {
            if v.iter().all(|&x| x < 10) {
                Ok(())
            } else {
                Err("found element >= 10".into())
            }
        })
        .expect_err("expected property to fail");

    assert_eq!(failure.minimal_input, vec![10]);

    let _ = std::fs::remove_dir_all(&seed_dir);
}
