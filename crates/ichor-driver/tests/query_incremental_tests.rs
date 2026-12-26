use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use ichor_driver::{
    check_file_incremental, check_file_with_cache, check_project_incremental, CheckOptions,
    FrontendCheckOptions, QueryKey,
};
use ichor_query::{default_resolve_import, CACHE_FILENAME};

static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn make_temp_dir(name: &str) -> PathBuf {
    let n = TEST_DIR_SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "ichor_driver_query_test_{}_{}_{}",
        name,
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Generates the reference 10-module, 200-function `.ichor` benchmark project.
fn generate_10m_200f_project(root: &Path) -> (PathBuf, PathBuf) {
    let num_modules = 10usize;
    let fns_per_mod = 20usize;
    let mut imports = Vec::new();
    let mut calls = Vec::new();

    for m in 0..num_modules {
        let mut lines = Vec::new();
        for f in 0..fns_per_mod {
            let idx = m * fns_per_mod + f;
            let a = (idx % 17) + 1;
            let b = (idx % 13) + 3;
            let c = (idx % 7) + 2;
            let threshold = 50 + (idx % 11) * 10;
            lines.push(format!(
                "fn mod_{m}_fn_{f}(x: i64) -> i64 {{\n\
                 \x20   let mut acc = x + {a};\n\
                 \x20   let y = acc * {b};\n\
                 \x20   if y > {threshold} {{\n\
                 \x20       acc = y - {a};\n\
                 \x20   }} else {{\n\
                 \x20       acc = y + {b};\n\
                 \x20   }}\n\
                 \x20   let z = acc + {c};\n\
                 \x20   return z;\n\
                 }}\n"
            ));
            let arg = idx % 23;
            calls.push(format!("    total += mod_{m}_fn_{f}({arg});"));
        }
        let mod_path = root.join(format!("mod_{m}.ichor"));
        std::fs::write(&mod_path, lines.join("\n")).unwrap();
        imports.push(format!("import mod_{m};"));
    }

    let main_path = root.join("main.ichor");
    let main_src = format!(
        "{}\n\nfn main() {{\n    let mut total = 0;\n{}\n    println_i64(total);\n}}\n",
        imports.join("\n"),
        calls.join("\n")
    );
    std::fs::write(&main_path, main_src).unwrap();
    (main_path, root.join("mod_0.ichor"))
}

#[test]
fn ten_module_single_fn_body_edit_rechecks_only_that_fn_and_zero_dependents() {
    let dir = make_temp_dir("ten_mod_inc");
    let (main_path, mod_0_path) = generate_10m_200f_project(&dir);
    let cache_dir = dir.join(".ichor-cache");

    // 1. Clean check (primes disk cache)
    let out_clean =
        check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    assert!(
        out_clean.diagnostics.is_empty(),
        "unexpected diagnostics on clean 10-module project: {:?}",
        out_clean.diagnostics
    );
    assert!(!out_clean.stats.disk_cache_loaded);
    assert_eq!(out_clean.module_files.len(), 11);
    assert_eq!(out_clean.stats.reexecuted_typecheck_fns().len(), 201);

    // 2. Edit ONLY the body of `mod_0_fn_0` in `mod_0.ichor` (inserting an extra statement
    //    so all subsequent functions' byte offsets shift!)
    let mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    let edited_mod_0 = mod_0_src.replacen(
        "let mut acc = x + 1;",
        "let mut acc = x + 99;\n    acc = acc + 1;",
        1,
    );
    assert_ne!(mod_0_src, edited_mod_0);
    std::fs::write(&mod_0_path, edited_mod_0).unwrap();

    // 3. Warm-cache incremental check
    let out_inc = check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    assert!(
        out_inc.diagnostics.is_empty(),
        "unexpected diagnostics on incremental check: {:?}",
        out_inc.diagnostics
    );
    assert!(out_inc.stats.disk_cache_loaded);
    assert!(!out_inc.stats.disk_cache_fallback);

    // Acceptance criterion: ONLY `mod_0_fn_0` typecheck query re-executes!
    let rechecked_fns = out_inc.stats.reexecuted_typecheck_fns();
    assert_eq!(
        rechecked_fns.len(),
        1,
        "expected exactly 1 function re-checked, got {:?}",
        rechecked_fns
    );
    assert_eq!(rechecked_fns[0].1, "mod_0_fn_0");

    // Zero dependent modules (`main.ichor`, `mod_1..mod_9`) are re-parsed or re-checked!
    let mod_0_canon = std::fs::canonicalize(&mod_0_path).unwrap();
    let mod_0_id = out_inc.module_ids[&mod_0_canon];
    assert_eq!(out_inc.stats.reexecuted_parses(), vec![mod_0_id]);

    for key in &out_inc.stats.reexecuted_queries {
        match key {
            QueryKey::FileSource(m)
            | QueryKey::LexModule(m)
            | QueryKey::ParseModule(m)
            | QueryKey::ModuleImports(m)
            | QueryKey::ModuleSignature(m)
            | QueryKey::FnBodyAst(m, _)
            | QueryKey::TypecheckFnBody(m, _)
            | QueryKey::TypecheckModuleStatics(m) => {
                assert_eq!(
                    *m, mod_0_id,
                    "dependent/unrelated module {:?} should not re-execute query {:?}",
                    m, key
                );
            }
            QueryKey::NameResolution(m) => {
                panic!(
                    "NameResolution({:?}) should have been green via early cutoff!",
                    m
                );
            }
        }
    }

    // Early cutoff and green hits must both be recorded
    assert!(out_inc.stats.early_cutoffs >= 2);
    assert!(out_inc.stats.green_hits >= 200);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_diagnostics_match_clean_diagnostics_across_edits() {
    let dir = make_temp_dir("inc_vs_clean_parity");
    let mod_a = dir.join("mod_a.ichor");
    let main_f = dir.join("main.ichor");
    let cache_dir = dir.join(".ichor-cache");

    // Step 1: valid project
    std::fs::write(
        &mod_a,
        "fn ok_fn(x: i64) -> i64 {\n    return x + 1;\n}\n\
         fn target_fn(x: i64) -> i64 {\n    return x + 2;\n}\n",
    )
    .unwrap();
    std::fs::write(
        &main_f,
        "import mod_a;\nfn main() {\n    let v: i64 = target_fn(ok_fn(3));\n    println_i64(v);\n}\n",
    )
    .unwrap();

    let res = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(res.is_ok());

    // Step 2: introduce a type error inside `target_fn` body
    std::fs::write(
        &mod_a,
        "fn ok_fn(x: i64) -> i64 {\n    return x + 1;\n}\n\
         fn target_fn(x: i64) -> i64 {\n    let bad: bool = x + 2;\n    return x;\n}\n",
    )
    .unwrap();

    let inc_err = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    let clean_err = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert!(!clean_err.diagnostics.is_empty());
    assert_eq!(
        inc_err.diagnostics, clean_err.diagnostics,
        "incremental diagnostics must match clean diagnostics exactly"
    );

    // Step 3: add lines above `target_fn` (shifting its byte spans!) and verify spans match clean!
    std::fs::write(
        &mod_a,
        "fn ok_fn(x: i64) -> i64 {\n    let a = x + 1;\n    let b = a + 2;\n    return b;\n}\n\
         fn target_fn(x: i64) -> i64 {\n    let bad: bool = x + 2;\n    return x;\n}\n",
    )
    .unwrap();

    let inc_shifted = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    let clean_shifted = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert_eq!(
        inc_shifted.diagnostics, clean_shifted.diagnostics,
        "incremental diagnostics after span shift must match clean diagnostics byte-for-byte"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parallel_query_execution_produces_deterministic_diagnostics() {
    let dir = make_temp_dir("parallel_det");
    let mut imports = Vec::new();
    for m in 0..8 {
        let mod_path = dir.join(format!("m_{m}.ichor"));
        // Each module intentionally has 2 distinct type errors
        std::fs::write(
            &mod_path,
            format!(
                "fn f_{m}_a(x: i64) -> i64 {{\n    let bad: bool = x;\n    return x;\n}}\n\
                 fn f_{m}_b(x: i64) -> i64 {{\n    return unknown_var_{m};\n}}\n"
            ),
        )
        .unwrap();
        imports.push(format!("import m_{m};"));
    }
    let main_f = dir.join("main.ichor");
    std::fs::write(&main_f, format!("{}\nfn main() {{}}\n", imports.join("\n"))).unwrap();

    // Sequential reference run
    let seq_opts = FrontendCheckOptions {
        parallel: false,
        ..Default::default()
    };
    let baseline = check_project_incremental(&main_f, &default_resolve_import, &seq_opts);
    assert_eq!(baseline.diagnostics.len(), 16);

    // 10 consecutive parallel runs must all match the sequential reference identically
    let par_opts = FrontendCheckOptions {
        parallel: true,
        ..Default::default()
    };
    for run in 0..10 {
        let out = check_project_incremental(&main_f, &default_resolve_import, &par_opts);
        assert_eq!(
            out.diagnostics, baseline.diagnostics,
            "parallel run {} diverged from deterministic diagnostic order",
            run
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn corrupted_truncated_and_stale_cache_safely_recovers() {
    let dir = make_temp_dir("cache_recovery");
    let (main_path, _) = generate_10m_200f_project(&dir);
    let cache_dir = dir.join(".ichor-cache");
    let cache_file = cache_dir.join(CACHE_FILENAME);

    let out1 = check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    assert!(out1.diagnostics.is_empty());
    assert!(cache_file.is_file());

    // Truncate cache file to half its length
    let full_bytes = std::fs::read(&cache_file).unwrap();
    std::fs::write(&cache_file, &full_bytes[..full_bytes.len() / 2]).unwrap();

    let out_trunc = check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    assert!(out_trunc.diagnostics.is_empty());
    assert!(out_trunc.stats.disk_cache_fallback);
    assert!(!out_trunc.stats.disk_cache_loaded);

    // Flip a single byte in the middle of the newly saved cache -> checksum mismatch
    let mut flipped = std::fs::read(&cache_file).unwrap();
    let mid = flipped.len() / 2;
    flipped[mid] ^= 0xFF;
    std::fs::write(&cache_file, &flipped).unwrap();

    let out_flip = check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    assert!(out_flip.diagnostics.is_empty());
    assert!(out_flip.stats.disk_cache_fallback);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejects_non_ichor_extension_and_reports_cross_module_type_cycles() {
    let dir = make_temp_dir("ext_and_cycles");

    // Non-.ichor file must be rejected with E0123
    let bad_ext = dir.join("main.rs");
    std::fs::write(&bad_ext, "fn main() {}\n").unwrap();
    let out_bad = check_file_incremental(&bad_ext, None, &CheckOptions::default());
    assert!(out_bad.diagnostics.iter().any(|d| d.code == "E0123"));

    // Cross-module mutual struct cycle: a.ichor defines A { b: B }, b.ichor defines B { a: A }
    let mod_a = dir.join("mod_a.ichor");
    let mod_b = dir.join("mod_b.ichor");
    let main_f = dir.join("main.ichor");
    std::fs::write(&mod_a, "struct A { b: B }\n").unwrap();
    std::fs::write(&mod_b, "struct B { a: A }\n").unwrap();
    std::fs::write(
        &main_f,
        "import mod_a;\nimport mod_b;\nfn main() {}\n",
    )
    .unwrap();

    let out_cycle = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert!(
        out_cycle.diagnostics.iter().any(|d| d.code == "E0243"),
        "expected E0243 cross-module circular type dependency, got {:?}",
        out_cycle.diagnostics
    );

    let _ = std::fs::remove_dir_all(&dir);
}
