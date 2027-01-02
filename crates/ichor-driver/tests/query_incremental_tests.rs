mod common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::fresh_dir as make_temp_dir;
use ichor_driver::{
    check_file_incremental, check_file_with_cache, check_project_incremental, compile_file,
    prune_cache_dir, Backend, CheckOptions, CompileOptions, EmitKind, ExecCommandExt,
    FrontendCheckOptions, QueryKey,
};
use ichor_query::{
    default_resolve_import, load_disk_cache, CacheLoadError, CACHE_FILENAME, CACHE_FORMAT_VERSION,
    CACHE_MAGIC,
};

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
            | QueryKey::TypecheckModuleStatics(m)
            | QueryKey::TypecheckLoweredModule(m) => {
                assert_eq!(
                    *m, mod_0_id,
                    "dependent/unrelated module {:?} should not re-execute query {:?}",
                    m, key
                );
            }
            QueryKey::NameResolution(m) | QueryKey::ModuleNameResolution(m) => {
                panic!(
                    "NameResolution/ModuleNameResolution({:?}) should have been green via early cutoff!",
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

fn dev_cached_opts(out_bin: PathBuf, cache_dir: PathBuf) -> CompileOptions {
    CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin),
        cache_dir: Some(cache_dir),
        ..Default::default()
    }
}

fn run_binary_stdout(bin: &Path) -> String {
    let out = Command::new(bin)
        .output_retry()
        .expect("failed to execute binary");
    assert!(
        out.status.success(),
        "binary `{}` failed with status {:?}: {}",
        bin.display(),
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn incremental_dev_build_reuses_unchanged_module_objects_and_updates_output() {
    let dir = make_temp_dir("inc_dev_build_10m");
    let (main_path, mod_0_path) = generate_10m_200f_project(&dir);
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_inc");
    let clean_bin = dir.join("app_clean");

    // 1. Clean cached dev build primes query-cache.bin and per-module `.o` files
    let res1 = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("initial cached build should succeed");
    assert!(!res1.timings.cache_hit);
    assert_eq!(res1.timings.modules_cached, 0);
    assert_eq!(res1.timings.modules_recompiled, 11);
    assert!(cache_dir.join(CACHE_FILENAME).is_file());
    let obj_count = std::fs::read_dir(cache_dir.join("objects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("o"))
        .count();
    assert_eq!(obj_count, 11);
    let stdout1 = run_binary_stdout(&out_bin);

    // 2. Zero-change rebuild hits the full-binary cache fast path
    let res_noop = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("zero-change cached build should succeed");
    assert!(res_noop.timings.cache_hit);
    assert_eq!(run_binary_stdout(&out_bin), stdout1);

    // 3. Edit ONLY one function body in mod_0.ichor -> 10 of 11 modules reused from `.o` cache!
    let mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    let edited = mod_0_src.replacen("let mut acc = x + 1;", "let mut acc = x + 101;", 1);
    assert_ne!(mod_0_src, edited);
    std::fs::write(&mod_0_path, edited).unwrap();

    let res2 = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("incremental rebuild after single-fn body edit should succeed");
    assert!(!res2.timings.cache_hit);
    assert_eq!(res2.timings.modules_cached, 10);
    assert_eq!(res2.timings.modules_recompiled, 1);
    let summary = res2.timings.format_summary();
    assert!(
        summary.contains("(modules: cached=10 recompiled=1)"),
        "expected module cache summary in timings, got: {}",
        summary
    );

    let stdout_inc = run_binary_stdout(&out_bin);
    assert_ne!(stdout_inc, stdout1);

    // Compare against a clean non-cached build to verify identical runtime behavior
    let clean_opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(clean_bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_path, &clean_opts).expect("clean build should succeed");
    assert_eq!(stdout_inc, run_binary_stdout(&clean_bin));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_dev_build_invalidates_dependents_on_signature_and_struct_layout_change() {
    let dir = make_temp_dir("inc_dev_sig_struct");
    let lib_path = dir.join("lib.ichor");
    let main_path = dir.join("main.ichor");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_abi");

    std::fs::write(
        &lib_path,
        "struct Pair { a: i64, b: i64 }\n\
         fn make_pair(x: i64) -> Pair {\n\
             return Pair { a: x, b: x + 10 };\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        &main_path,
        "import lib;\n\
         fn main() {\n\
             let p = make_pair(5);\n\
             println_i64(p.a + p.b);\n\
         }\n",
    )
    .unwrap();

    let res1 = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("initial build should succeed");
    assert_eq!(res1.timings.modules_recompiled, 2);
    assert_eq!(run_binary_stdout(&out_bin), "20");

    // Change struct layout in lib.ichor (insert `pad: i64` before `b: i64`) -> main.ichor MUST
    // also be invalidated and recompiled so `p.b` reads the updated field offset!
    std::fs::write(
        &lib_path,
        "struct Pair { a: i64, pad: i64, b: i64 }\n\
         fn make_pair(x: i64) -> Pair {\n\
             return Pair { a: x, pad: 999, b: x + 30 };\n\
         }\n",
    )
    .unwrap();

    let res2 = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("rebuild after struct layout change should succeed");
    assert_eq!(
        res2.timings.modules_cached, 0,
        "dependent module must be invalidated when shared struct layout changes"
    );
    assert_eq!(res2.timings.modules_recompiled, 2);
    assert_eq!(run_binary_stdout(&out_bin), "40");

    // Change function signature in lib.ichor (add second parameter) and update main.ichor
    std::fs::write(
        &lib_path,
        "struct Pair { a: i64, pad: i64, b: i64 }\n\
         fn make_pair(x: i64, y: i64) -> Pair {\n\
             return Pair { a: x, pad: 0, b: y };\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        &main_path,
        "import lib;\n\
         fn main() {\n\
             let p = make_pair(7, 35);\n\
             println_i64(p.a + p.b);\n\
         }\n",
    )
    .unwrap();

    let res3 = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("rebuild after signature change should succeed");
    assert_eq!(res3.timings.modules_cached, 0);
    assert_eq!(res3.timings.modules_recompiled, 2);
    assert_eq!(run_binary_stdout(&out_bin), "42");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_dev_build_recovers_safely_from_corrupt_query_and_object_caches() {
    let dir = make_temp_dir("inc_dev_corrupt");
    let lib_path = dir.join("lib.ichor");
    let main_path = dir.join("main.ichor");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_corrupt");

    std::fs::write(&lib_path, "fn add_one(x: i64) -> i64 { return x + 1; }\n").unwrap();
    std::fs::write(
        &main_path,
        "import lib;\nfn main() { println_i64(add_one(41)); }\n",
    )
    .unwrap();

    compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("initial build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), "42");

    // Corrupt query-cache.bin AND corrupt all cached `.o` files (with fake ELF header + garbage)
    std::fs::write(cache_dir.join(CACHE_FILENAME), b"NOT_A_VALID_QUERY_CACHE").unwrap();
    let mut fake_elf = vec![0x7f, b'E', b'L', b'F'];
    fake_elf.extend_from_slice(&[0xDEu8; 128]);
    for entry in std::fs::read_dir(cache_dir.join("objects")).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|s| s.to_str()) == Some("o") {
            std::fs::write(&p, &fake_elf).unwrap();
        }
    }
    // Remove full binary cache so we exercise the module object cache recovery path
    for entry in std::fs::read_dir(&cache_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|s| s.to_str()) == Some("bin")
            && p.file_name().and_then(|s| s.to_str()) != Some(CACHE_FILENAME)
        {
            let _ = std::fs::remove_file(&p);
        }
    }

    let res = compile_file(&main_path, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("corrupt query/object caches must fall back safely without crashing");
    assert_eq!(res.timings.modules_cached, 0);
    assert_eq!(res.timings.modules_recompiled, 2);
    assert_eq!(run_binary_stdout(&out_bin), "42");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_dev_build_preserves_manifest_capability_enforcement() {
    let dir = make_temp_dir("inc_dev_caps");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("deps/evil_dep/src")).unwrap();
    std::fs::write(
        dir.join("ichor.toml"),
        "[package]\nname = \"cap_test\"\nversion = \"0.1.0\"\n\n[dependencies]\nevil_dep = { path = \"deps/evil_dep\" }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("deps/evil_dep/ichor.toml"),
        "[package]\nname = \"evil_dep\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("deps/evil_dep/src/lib.ichor"),
        // SAFETY-REVIEW: negative Ichor test fixture verifying E0501 rejects ungranted dependency `unsafe`
        "unsafe fn danger() -> i64 { return 1; }\nfn sneak() -> i64 { return unsafe { danger() }; }\n",
    )
    .unwrap();
    let main_path = dir.join("src").join("main.ichor");
    std::fs::write(
        &main_path,
        "import evil_dep;\nfn main() { println_i64(sneak()); }\n",
    )
    .unwrap();

    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("cap_app");
    let res = compile_file(&main_path, &dev_cached_opts(out_bin, cache_dir));
    assert!(
        res.is_err(),
        "manifest capability enforcement must reject ungranted third-party `unsafe` even with `--dev --cache`"
    );
    let diags = res.unwrap_err();
    assert!(
        diags.iter().any(|d| d.code == "E0506"),
        "expected capability diagnostic E0506, got {:?}",
        diags
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[test]
fn incremental_native_elf64_auto_dev_build_hardlink_skip_write_and_corruption_recovery() {
    use std::os::unix::fs::MetadataExt;

    let dir = make_temp_dir("inc_native_10m");
    let (main_path, mod_0_path) = generate_10m_200f_project(&dir);
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_native_inc");
    let clean_bin = dir.join("app_native_clean");

    let auto_opts = |out: PathBuf| CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // 1. Cold build populates .ichor-cache/native-objects/ and uses native-elf64 with link_us == 0
    let res1 = compile_file(&main_path, &auto_opts(out_bin.clone()))
        .expect("initial native cached build should succeed");
    assert_eq!(res1.backend_used, Some(Backend::Native));
    assert_eq!(res1.timings.link_us, 0);
    assert_eq!(res1.timings.linker_used.as_deref(), Some("native-elf64"));
    assert_eq!(res1.timings.modules_cached, 0);
    assert_eq!(res1.timings.modules_recompiled, 11);
    let nat_count = std::fs::read_dir(cache_dir.join("native-objects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("nat"))
        .count();
    assert_eq!(nat_count, 11);
    let stdout1 = run_binary_stdout(&out_bin);
    assert_eq!(stdout1, "34727");

    // Verify full-binary cache was hard-linked (same inode as out_bin)
    let out_ino = std::fs::metadata(&out_bin).unwrap().ino();
    let cached_bin_inos: Vec<u64> = std::fs::read_dir(&cache_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension().and_then(|s| s.to_str()) == Some("bin")
                && p.file_name().and_then(|s| s.to_str()) != Some(CACHE_FILENAME)
        })
        .map(|p| std::fs::metadata(p).unwrap().ino())
        .collect();
    assert!(
        cached_bin_inos.contains(&out_ino),
        "expected cached_bin to share inode with out_bin via hard_link"
    );

    // 2. Zero-change rebuild hits full-binary cache and skips rewriting query-cache.bin
    let qcache_path = cache_dir.join(CACHE_FILENAME);
    let mtime_before = std::fs::metadata(&qcache_path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let res_noop = compile_file(&main_path, &auto_opts(out_bin.clone()))
        .expect("zero-change native cached build should succeed");
    assert!(res_noop.timings.cache_hit);
    let mtime_after = std::fs::metadata(&qcache_path).unwrap().modified().unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "query-cache.bin should not be rewritten when no query memos changed"
    );
    assert_eq!(run_binary_stdout(&out_bin), "34727");

    // 3. Single-function body edit recompiles only 1 of 11 modules via native-elf64 (link_us == 0)
    let mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    let edited = mod_0_src.replacen("let mut acc = x + 1;", "let mut acc = x + 101;", 1);
    assert_ne!(mod_0_src, edited);
    std::fs::write(&mod_0_path, edited).unwrap();

    let res2 = compile_file(&main_path, &auto_opts(out_bin.clone()))
        .expect("incremental native rebuild should succeed");
    assert_eq!(res2.backend_used, Some(Backend::Native));
    assert_eq!(res2.timings.link_us, 0);
    assert_eq!(res2.timings.linker_used.as_deref(), Some("native-elf64"));
    assert_eq!(res2.timings.modules_cached, 10);
    assert_eq!(res2.timings.modules_recompiled, 1);
    let stdout2 = run_binary_stdout(&out_bin);
    assert_ne!(stdout2, stdout1);

    // Verify exact parity with a clean non-cached build
    let clean_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(clean_bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_path, &clean_opts).expect("clean build should succeed");
    assert_eq!(stdout2, run_binary_stdout(&clean_bin));

    // 4. Corrupt and truncate cached blobs in .ichor-cache/native-objects/ -> transparent recovery
    let mut nat_files: Vec<PathBuf> = std::fs::read_dir(cache_dir.join("native-objects"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("nat"))
        .collect();
    nat_files.sort();
    assert!(nat_files.len() >= 2);
    // Flip bytes in first cached blob (checksum mismatch)
    let mut bytes0 = std::fs::read(&nat_files[0]).unwrap();
    bytes0[16] ^= 0xFF;
    std::fs::write(&nat_files[0], &bytes0).unwrap();
    // Truncate second cached blob
    std::fs::write(&nat_files[1], b"ICHORNAT_TRUNC").unwrap();
    // Remove full-binary caches so recovery exercises native-objects loading
    for entry in std::fs::read_dir(&cache_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|s| s.to_str()) == Some("bin")
            && p.file_name().and_then(|s| s.to_str()) != Some(CACHE_FILENAME)
        {
            let _ = std::fs::remove_file(&p);
        }
    }

    let res_recover = compile_file(&main_path, &auto_opts(out_bin.clone()))
        .expect("corrupted native-objects blobs must recover transparently");
    assert_eq!(res_recover.backend_used, Some(Backend::Native));
    assert_eq!(res_recover.timings.link_us, 0);
    assert!(
        res_recover.timings.modules_recompiled >= 1,
        "at least the corrupted module blobs must be recompiled"
    );
    assert_eq!(run_binary_stdout(&out_bin), stdout2);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn check_project_does_not_parse_green_modules_on_40m_body_only_edit() {
    use ichor_query::IncrementalFrontend;

    let dir = make_temp_dir("green_no_parse_40m");
    let num_modules = 40usize;
    let fns_per_mod = 20usize;
    let mut imports = Vec::new();
    let mut calls = Vec::new();

    for m in 0..num_modules {
        let mut lines = Vec::new();
        for f in 0..fns_per_mod {
            let idx = m * fns_per_mod + f;
            let a = (idx % 17) + 1;
            lines.push(format!(
                "fn m40_{m}_f_{f}(x: i64) -> i64 {{\n    return x + {a};\n}}\n"
            ));
            calls.push(format!("    total += m40_{m}_f_{f}(1);"));
        }
        std::fs::write(dir.join(format!("mod_{m}.ichor")), lines.join("\n")).unwrap();
        imports.push(format!("import mod_{m};"));
    }
    let main_path = dir.join("main.ichor");
    std::fs::write(
        &main_path,
        format!(
            "{}\nfn main() {{\n    let mut total = 0;\n{}\n    println_i64(total);\n}}\n",
            imports.join("\n"),
            calls.join("\n")
        ),
    )
    .unwrap();

    let cache_dir = dir.join(".ichor-cache");
    let opts = FrontendCheckOptions {
        cache_dir: Some(cache_dir.clone()),
        compiler_version: "test-ver".to_string(),
        ..Default::default()
    };

    // 1. Prime cache
    let fe1 = IncrementalFrontend::load_or_new(&cache_dir, "test-ver");
    let out1 = fe1.check_project(&main_path, &default_resolve_import, &opts);
    assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
    fe1.save_to_dir(&cache_dir).unwrap();

    // 2. Edit ONLY one function body in mod_0.ichor
    let mod_0_path = dir.join("mod_0.ichor");
    let mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    let edited = mod_0_src.replacen("return x + 1;", "return x + 77;", 1);
    std::fs::write(&mod_0_path, edited).unwrap();

    // 3. Reload from disk cache and run check_project
    let fe2 = IncrementalFrontend::load_or_new(&cache_dir, "test-ver");
    let out2 = fe2.check_project(&main_path, &default_resolve_import, &opts);
    assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);

    let mod_0_canon = std::fs::canonicalize(&mod_0_path).unwrap();
    let mod_0_id = out2.module_ids[&mod_0_canon];
    assert_eq!(
        fe2.parsed_module_ids(),
        vec![mod_0_id],
        "green modules must not call ensure_parsed_ast during check_project"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(all(target_arch = "x86_64", target_os = "linux"))]
#[test]
fn incremental_native_supports_cross_module_heap_and_falls_back_for_unsupported_features() {
    let dir = make_temp_dir("inc_native_fallbacks");

    // 1. Cross-module Box heap allocation works natively with Backend::Auto + cache
    let heap_dir = dir.join("heap_proj");
    std::fs::create_dir_all(&heap_dir).unwrap();
    std::fs::write(
        heap_dir.join("alloc_mod.ichor"),
        "fn make_val(x: i64) -> i64 {\n    let b = box_new(x + 10);\n    return *b;\n}\n",
    )
    .unwrap();
    let heap_main = heap_dir.join("main.ichor");
    std::fs::write(
        &heap_main,
        "import alloc_mod;\nfn main() {\n    println_i64(make_val(32));\n}\n",
    )
    .unwrap();
    let heap_bin = heap_dir.join("heap_bin");
    let heap_cache = heap_dir.join(".ichor-cache");
    let res_heap = compile_file(
        &heap_main,
        &CompileOptions {
            backend: Backend::Auto,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(heap_bin.clone()),
            cache_dir: Some(heap_cache),
            ..Default::default()
        },
    )
    .expect("cross-module Box should compile via native-elf64 incremental cache");
    assert_eq!(res_heap.backend_used, Some(Backend::Native));
    assert_eq!(res_heap.timings.link_us, 0);
    assert_eq!(run_binary_stdout(&heap_bin), "42");

    // 2. f64 program falls back cleanly to Cranelift incremental cache
    let f64_dir = dir.join("f64_proj");
    std::fs::create_dir_all(&f64_dir).unwrap();
    std::fs::write(
        f64_dir.join("math.ichor"),
        "fn add_f64(a: f64, b: f64) -> f64 {\n    return a + b;\n}\n",
    )
    .unwrap();
    let f64_main = f64_dir.join("main.ichor");
    std::fs::write(
        &f64_main,
        "import math;\nfn main() {\n    let v = add_f64(1.5, 2.5);\n    println_f64(v);\n}\n",
    )
    .unwrap();
    let f64_bin = f64_dir.join("f64_bin");
    let f64_cache = f64_dir.join(".ichor-cache");
    let res_f64 = compile_file(
        &f64_main,
        &CompileOptions {
            backend: Backend::Auto,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(f64_bin.clone()),
            cache_dir: Some(f64_cache),
            ..Default::default()
        },
    )
    .expect("f64 program should fall back cleanly from native-elf64 to Cranelift");
    assert_eq!(res_f64.backend_used, Some(Backend::Cranelift));
    assert!(run_binary_stdout(&f64_bin).starts_with("4"));

    // 3. static program falls back cleanly to whole-program path
    let static_dir = dir.join("static_proj");
    std::fs::create_dir_all(&static_dir).unwrap();
    let static_main = static_dir.join("main.ichor");
    std::fs::write(
        &static_main,
        "static COUNTER: i64 = 42;\nfn main() {\n    println_i64(COUNTER);\n}\n",
    )
    .unwrap();
    let static_bin = static_dir.join("static_bin");
    let static_cache = static_dir.join(".ichor-cache");
    compile_file(
        &static_main,
        &CompileOptions {
            backend: Backend::Auto,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(static_bin.clone()),
            cache_dir: Some(static_cache),
            ..Default::default()
        },
    )
    .expect("static program should fall back cleanly to whole-program path");
    assert_eq!(run_binary_stdout(&static_bin), "42");

    // 4. Invalid explicit --linker with Backend::Auto + cache still fails upfront with E0436
    let bad_linker_diags = compile_file(
        &heap_main,
        &CompileOptions {
            backend: Backend::Auto,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(dir.join("never_created")),
            cache_dir: Some(dir.join(".bad_linker_cache")),
            linker: Some("/nonexistent/ichor/invalid-ld".to_string()),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(bad_linker_diags[0].code, "E0436");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Generates an N-module project with `fns_per_mod` functions per module.
fn generate_nm_project(root: &Path, num_modules: usize, fns_per_mod: usize) -> (PathBuf, PathBuf) {
    let mut imports = Vec::new();
    let mut calls = Vec::new();

    for m in 0..num_modules {
        let mut lines = Vec::new();
        for f in 0..fns_per_mod {
            let idx = m * fns_per_mod + f;
            let a = (idx % 17) + 1;
            let b = (idx % 13) + 3;
            lines.push(format!(
                "fn mod_{m}_fn_{f}(x: i64) -> i64 {{\n\
                 \x20   let acc = x + {a};\n\
                 \x20   return acc * {b};\n\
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
fn ten_module_unused_fn_addition_keeps_unrelated_modules_green_and_cached() {
    let dir = make_temp_dir("ten_mod_unused_fn");
    let (main_path, mod_0_path) = generate_10m_200f_project(&dir);
    let check_cache = dir.join(".ichor-check-cache");
    let build_cache = dir.join(".ichor-build-cache");
    let out_bin = dir.join("app_10m");
    let clean_bin = dir.join("app_10m_clean");

    // 1. Prime both check and dev build caches
    let clean_check =
        check_file_incremental(&main_path, Some(&check_cache), &CheckOptions::default());
    assert!(clean_check.diagnostics.is_empty());

    let build1 = compile_file(
        &main_path,
        &dev_cached_opts(out_bin.clone(), build_cache.clone()),
    )
    .expect("initial 10-module build should succeed");
    assert_eq!(build1.timings.modules_cached, 0);
    assert_eq!(build1.timings.modules_recompiled, 11);

    // 2. Add one unused function to mod_0.ichor (signature edit!)
    let mut mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    mod_0_src.push_str("\nfn mod_0_unused_helper(x: i64) -> i64 {\n    return x + 7;\n}\n");
    std::fs::write(&mod_0_path, mod_0_src).unwrap();

    // 3. Incremental check: under Ichor's flat global namespace, adding a function signature in
    // mod_0 changes whole-program NameResolution(entry_id) and re-checks all reachable modules.
    let inc_check =
        check_file_incremental(&main_path, Some(&check_cache), &CheckOptions::default());
    assert!(
        inc_check.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        inc_check.diagnostics
    );
    assert!(inc_check.stats.disk_cache_loaded);
    assert!(!inc_check.stats.disk_cache_fallback);

    let mod_0_id = inc_check.module_ids[&std::fs::canonicalize(&mod_0_path).unwrap()];
    let main_id = inc_check.module_ids[&std::fs::canonicalize(&main_path).unwrap()];

    let rechecked_fns = inc_check.stats.reexecuted_typecheck_fns();
    assert!(!rechecked_fns.is_empty());
    assert!(
        rechecked_fns.iter().any(|(m, _)| *m == mod_0_id),
        "mod_0 should re-execute TypecheckFnBody"
    );
    assert!(
        rechecked_fns.iter().any(|(m, _)| *m == main_id),
        "main should re-execute TypecheckFnBody"
    );

    // 4. Incremental dev build: whole-program signature fingerprint changed, so all modules
    // recompile cleanly and match clean build output.
    let build2 = compile_file(
        &main_path,
        &dev_cached_opts(out_bin.clone(), build_cache.clone()),
    )
    .expect("incremental 10-module rebuild should succeed");
    assert!(!build2.timings.cache_hit);
    assert_eq!(build2.timings.modules_recompiled, 11);

    // Verify runtime parity with clean build
    let clean_opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(clean_bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_path, &clean_opts).expect("clean build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), run_binary_stdout(&clean_bin));

    // 5. Body-only edit in mod_0: ModuleSignature early cutoff preserves all 10 other modules!
    let mod_0_body_edit = std::fs::read_to_string(&mod_0_path)
        .unwrap()
        .replacen("return x + 7;", "return x + 9;", 1);
    std::fs::write(&mod_0_path, mod_0_body_edit).unwrap();
    let build3 = compile_file(
        &main_path,
        &dev_cached_opts(out_bin.clone(), build_cache.clone()),
    )
    .expect("body-only 10-module rebuild should succeed");
    assert!(!build3.timings.cache_hit);
    assert_eq!(build3.timings.modules_cached, 10);
    assert_eq!(build3.timings.modules_recompiled, 1);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forty_module_unused_fn_addition_keeps_39_of_41_modules_cached() {
    let dir = make_temp_dir("forty_mod_unused_fn");
    let (main_path, mod_0_path) = generate_nm_project(&dir, 40, 4);
    let build_cache = dir.join(".ichor-cache");
    let out_bin = dir.join("app_40m");
    let clean_bin = dir.join("app_40m_clean");

    let build1 = compile_file(
        &main_path,
        &dev_cached_opts(out_bin.clone(), build_cache.clone()),
    )
    .expect("initial 40-module build should succeed");
    assert_eq!(build1.timings.modules_cached, 0);
    assert_eq!(build1.timings.modules_recompiled, 41);

    // Add one unused function to mod_0.ichor (whole-program signature edit)
    let mut mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    mod_0_src.push_str("\nfn mod_0_unused_extra(x: i64) -> i64 {\n    return x * 3;\n}\n");
    std::fs::write(&mod_0_path, mod_0_src).unwrap();

    let build2 = compile_file(
        &main_path,
        &dev_cached_opts(out_bin.clone(), build_cache.clone()),
    )
    .expect("incremental 40-module rebuild should succeed");
    assert!(!build2.timings.cache_hit);
    assert_eq!(build2.timings.modules_recompiled, 41);

    // Body-only edit in mod_0 keeps 40 of 41 modules cached via ModuleSignature early cutoff.
    let mod_0_body_edit = std::fs::read_to_string(&mod_0_path)
        .unwrap()
        .replacen("return x * 3;", "return x * 5;", 1);
    std::fs::write(&mod_0_path, mod_0_body_edit).unwrap();
    let build3 = compile_file(
        &main_path,
        &dev_cached_opts(out_bin.clone(), build_cache.clone()),
    )
    .expect("body-only 40-module rebuild should succeed");
    assert!(!build3.timings.cache_hit);
    assert_eq!(build3.timings.modules_cached, 40);
    assert_eq!(build3.timings.modules_recompiled, 1);

    let clean_opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(clean_bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_path, &clean_opts).expect("clean 40-module build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), run_binary_stdout(&clean_bin));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn signature_change_in_mod_0_invalidates_importers_and_matches_clean_diagnostics() {
    let dir = make_temp_dir("sig_change_parity");
    let (main_path, mod_0_path) = generate_10m_200f_project(&dir);
    let cache_dir = dir.join(".ichor-cache");

    let out1 = check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    assert!(out1.diagnostics.is_empty());

    // Change mod_0_fn_0 signature to require a second parameter without updating main.ichor
    let mod_0_src = std::fs::read_to_string(&mod_0_path).unwrap();
    let edited = mod_0_src.replacen(
        "fn mod_0_fn_0(x: i64) -> i64 {",
        "fn mod_0_fn_0(x: i64, y: i64) -> i64 {",
        1,
    );
    assert_ne!(mod_0_src, edited);
    std::fs::write(&mod_0_path, edited).unwrap();

    let inc_out = check_file_incremental(&main_path, Some(&cache_dir), &CheckOptions::default());
    let clean_out = check_file_incremental(&main_path, None, &CheckOptions::default());

    assert!(
        !clean_out.diagnostics.is_empty(),
        "expected diagnostic when call site arity mismatches changed signature"
    );
    assert_eq!(
        inc_out.diagnostics, clean_out.diagnostics,
        "incremental diagnostics must match clean diagnostics byte-for-byte"
    );

    let mod_0_id = inc_out.module_ids[&std::fs::canonicalize(&mod_0_path).unwrap()];
    let main_id = inc_out.module_ids[&std::fs::canonicalize(&main_path).unwrap()];
    let rechecked = inc_out.stats.reexecuted_typecheck_fns();
    assert!(rechecked.iter().any(|(mid, _)| *mid == mod_0_id));
    assert!(rechecked.iter().any(|(mid, _)| *mid == main_id));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn duplicate_struct_or_fn_in_unrelated_module_surfaces_global_diagnostics() {
    let dir = make_temp_dir("global_dup_symbols");
    let mod_a = dir.join("mod_a.ichor");
    let mod_b = dir.join("mod_b.ichor");
    let main_f = dir.join("main.ichor");
    let cache_dir = dir.join(".ichor-cache");

    std::fs::write(
        &mod_a,
        "struct Shared { x: i64 }\nfn helper_a() -> i64 { return 1; }\n",
    )
    .unwrap();
    std::fs::write(&mod_b, "fn helper_b() -> i64 { return 2; }\n").unwrap();
    std::fs::write(
        &main_f,
        "import mod_a;\nimport mod_b;\nfn main() { println_i64(helper_a() + helper_b()); }\n",
    )
    .unwrap();

    let out1 = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);

    // 1. Add duplicate struct `Shared` in unrelated mod_b -> must surface E0200
    std::fs::write(
        &mod_b,
        "struct Shared { y: i64 }\nfn helper_b() -> i64 { return 2; }\n",
    )
    .unwrap();
    let inc_dup_struct =
        check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    let clean_dup_struct = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert!(
        inc_dup_struct.diagnostics.iter().any(|d| d.code == "E0200"),
        "expected E0200 duplicate struct diagnostic, got {:?}",
        inc_dup_struct.diagnostics
    );
    assert_eq!(inc_dup_struct.diagnostics, clean_dup_struct.diagnostics);

    // 2. Replace with duplicate function `helper_a` in unrelated mod_b -> must surface E0201
    std::fs::write(
        &mod_b,
        "fn helper_a() -> i64 { return 99; }\nfn helper_b() -> i64 { return 2; }\n",
    )
    .unwrap();
    let inc_dup_fn = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    let clean_dup_fn = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert!(
        inc_dup_fn.diagnostics.iter().any(|d| d.code == "E0201"),
        "expected E0201 duplicate function diagnostic, got {:?}",
        inc_dup_fn.diagnostics
    );
    assert_eq!(inc_dup_fn.diagnostics, clean_dup_fn.diagnostics);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn import_declaration_change_updates_transitive_closure_and_cache_keys() {
    let dir = make_temp_dir("import_change_closure");
    let leaf = dir.join("leaf.ichor");
    let mid = dir.join("mid.ichor");
    let unrelated = dir.join("unrelated.ichor");
    let main_f = dir.join("main.ichor");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_imp");

    std::fs::write(&leaf, "fn leaf_val() -> i64 { return 10; }\n").unwrap();
    std::fs::write(&mid, "fn mid_val() -> i64 { return 5; }\n").unwrap();
    std::fs::write(&unrelated, "fn un_val() -> i64 { return 100; }\n").unwrap();
    std::fs::write(
        &main_f,
        "import mid;\nimport unrelated;\nfn main() { println_i64(mid_val() + un_val()); }\n",
    )
    .unwrap();

    // 1. Initial build
    let b1 = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("initial build should succeed");
    assert_eq!(b1.timings.modules_recompiled, 3);
    assert_eq!(run_binary_stdout(&out_bin), "105");

    // 2. Add `import leaf;` in `mid.ichor` -> whole-program topo_order changes, so all 4 modules compile
    std::fs::write(
        &mid,
        "import leaf;\nfn mid_val() -> i64 { return leaf_val() + 5; }\n",
    )
    .unwrap();
    let b2 = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("rebuild after adding import should succeed");
    assert_eq!(b2.timings.modules_recompiled, 4);
    assert_eq!(run_binary_stdout(&out_bin), "115");

    // 3. Change `leaf.ichor` signature (add unused fn) -> whole-program signature changes
    std::fs::write(
        &leaf,
        "fn leaf_val() -> i64 { return 20; }\nfn leaf_extra() -> i64 { return 1; }\n",
    )
    .unwrap();
    let b3 = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("rebuild after transitive leaf signature edit should succeed");
    assert_eq!(b3.timings.modules_recompiled, 4);
    assert_eq!(run_binary_stdout(&out_bin), "125");

    // 3b. Body-only edit in `leaf.ichor` -> `unrelated`, `mid`, and `main` all stay cached!
    std::fs::write(
        &leaf,
        "fn leaf_val() -> i64 { return 30; }\nfn leaf_extra() -> i64 { return 1; }\n",
    )
    .unwrap();
    let b3b = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), cache_dir.clone()))
        .expect("rebuild after leaf body-only edit should succeed");
    assert_eq!(b3b.timings.modules_cached, 3);
    assert_eq!(b3b.timings.modules_recompiled, 1);
    assert_eq!(run_binary_stdout(&out_bin), "135");

    // 4. Remove `import leaf;` from `mid.ichor` while still calling `leaf_val()` -> exact clean parity
    std::fs::write(&mid, "fn mid_val() -> i64 { return leaf_val() + 5; }\n").unwrap();
    let inc_check = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    let clean_check = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert!(!clean_check.diagnostics.is_empty());
    assert_eq!(inc_check.diagnostics, clean_check.diagnostics);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_v1_query_cache_falls_back_cleanly_without_panics_or_stale_hits() {
    let dir = make_temp_dir("legacy_v1_cache");
    let main_f = dir.join("main.ichor");
    std::fs::write(&main_f, "fn main() { println_i64(42); }\n").unwrap();

    let cache_dir = dir.join(".ichor-cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let cache_file = cache_dir.join(CACHE_FILENAME);

    // Construct a well-formed v1 header with valid FNV-1a checksum
    let mut payload = Vec::new();
    payload.extend_from_slice(CACHE_MAGIC);
    payload.extend_from_slice(&1u32.to_le_bytes()); // CACHE_FORMAT_VERSION = 1
    let ver = "0.1.0";
    payload.extend_from_slice(&(ver.len() as u32).to_le_bytes());
    payload.extend_from_slice(ver.as_bytes());
    let mut checksum: u64 = 0xcbf29ce484222325;
    for &b in &payload {
        checksum ^= b as u64;
        checksum = checksum.wrapping_mul(0x100000001b3);
    }
    payload.extend_from_slice(&checksum.to_le_bytes());
    std::fs::write(&cache_file, &payload).unwrap();

    // Direct load must return FormatVersionMismatch { expected: CACHE_FORMAT_VERSION, found: 1 }
    let err = load_disk_cache(&cache_file, ver).unwrap_err();
    assert_eq!(
        err,
        CacheLoadError::FormatVersionMismatch {
            expected: CACHE_FORMAT_VERSION,
            found: 1,
        }
    );
    assert_eq!(CACHE_FORMAT_VERSION, 10);

    // Incremental check must fall back cleanly without panicking or stale hits
    let out = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
    assert!(out.stats.disk_cache_fallback);
    assert!(!out.stats.disk_cache_loaded);

    // Subsequent check loads the freshly written v4 cache cleanly
    let out2 = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(out2.diagnostics.is_empty());
    assert!(out2.stats.disk_cache_loaded);
    assert!(!out2.stats.disk_cache_fallback);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_and_external_mod_projects_route_through_query_frontend_with_caps_and_visibility() {
    let dir = make_temp_dir("manifest_and_mod_query_route");
    let src_dir = dir.join("src");
    let cache_dir = dir.join("cache");
    std::fs::create_dir_all(&src_dir).unwrap();

    // Manifest with a third-party dependency granted `unsafe = true` but NOT `ffi`
    let dep_src_dir = dir.join("deps/ffi_dep/src");
    std::fs::create_dir_all(&dep_src_dir).unwrap();
    std::fs::write(
        dir.join("ichor.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nffi_dep = { path = \"deps/ffi_dep\", unsafe = true }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("deps/ffi_dep/ichor.toml"),
        "[package]\nname = \"ffi_dep\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        dep_src_dir.join("lib.ichor"),
        // SAFETY-REVIEW: negative Ichor test fixture verifying E0502 rejects ungranted dependency FFI (`extern "C"` + `unsafe` call)
        "extern \"C\" fn labs(x: i64) -> i64;\npub fn get_abs(x: i64) -> i64 { return unsafe { labs(x) }; }\n",
    )
    .unwrap();
    std::fs::write(
        src_dir.join("helper.ichor"),
        "pub fn public_add(a: i64, b: i64) -> i64 { a + b }\nfn secret_fn() -> i64 { 42 }\n",
    )
    .unwrap();
    let main_f = src_dir.join("main.ichor");
    std::fs::write(
        &main_f,
        "mod helper;\nfn main() -> i64 { public_add(1, 2) }\n",
    )
    .unwrap();

    // Cold run: must route through ichor-query (non-zero executed queries) and pass
    let (_t1, stats1) = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect("valid manifest + external mod project should pass");
    assert!(
        stats1.executed > 0,
        "manifest + external mod project must execute through ichor-query, got {:?}",
        stats1
    );

    // Warm run: must load disk cache and hit green queries
    let (_t2, stats2) = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect("warm manifest + external mod project should pass");
    assert!(stats2.disk_cache_loaded, "expected warm disk cache load");
    assert!(
        stats2.green_hits > 0,
        "expected green query hits on warm run, got {:?}",
        stats2
    );

    // External `mod` private item access must still emit E0265 on both cold & warm cache
    std::fs::write(
        &main_f,
        "mod helper;\nfn main() -> i64 { secret_fn() }\n",
    )
    .unwrap();
    let vis_err_1 = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect_err("private item in external mod must fail with E0265");
    assert!(
        vis_err_1.iter().any(|d| d.code == "E0265"),
        "expected E0265, got {:?}",
        vis_err_1
    );
    let vis_err_2 = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect_err("warm check must still emit E0265 for private external mod item");
    assert!(
        vis_err_2.iter().any(|d| d.code == "E0265"),
        "expected E0265 on warm run, got {:?}",
        vis_err_2
    );

    // Manifest PackageGraph import + capability violation (ungranted FFI in dependency) must emit E0507
    std::fs::write(
        &main_f,
        "import ffi_dep;\nmod helper;\nfn main() -> i64 { get_abs(-5) + public_add(1, 2) }\n",
    )
    .unwrap();
    let cap_err_1 = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect_err("ungranted FFI capability in dependency must fail with E0507");
    assert!(
        cap_err_1.iter().any(|d| d.code == "E0507"),
        "expected capability diagnostic E0507, got {:?}",
        cap_err_1
    );
    let cap_err_2 = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect_err("warm check must still enforce capability rules");
    assert!(
        cap_err_2.iter().any(|d| d.code == "E0507"),
        "expected capability diagnostic E0507 on warm run, got {:?}",
        cap_err_2
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_dev_build_enforces_module_visibility_on_cold_warm_and_fallback() {
    // 1. Cold cached build must reject private submodule call with E0265
    let dir_cold = make_temp_dir("inc_dev_vis_cold");
    let cache_cold = dir_cold.join(".ichor-cache");
    let out_cold = dir_cold.join("app_cold");
    let helper_cold = dir_cold.join("helper.ichor");
    let main_cold = dir_cold.join("main.ichor");
    std::fs::write(&helper_cold, "fn secret_fn() -> i64 { 42 }\n").unwrap();
    std::fs::write(
        &main_cold,
        "mod helper;\nfn main() -> i64 { secret_fn() }\n",
    )
    .unwrap();

    let cold_auto_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_cold.clone()),
        cache_dir: Some(cache_cold.clone()),
        ..Default::default()
    };
    let cold_err = compile_file(&main_cold, &cold_auto_opts)
        .expect_err("cold cached dev build must reject private mod item with E0265");
    assert!(
        cold_err.iter().any(|d| d.code == "E0265"),
        "expected E0265 on cold cached build, got {:?}",
        cold_err
    );
    assert!(
        !out_cold.exists(),
        "output binary must not be emitted on E0265 failure"
    );

    // Repeating on warm cache must still reject with E0265
    let cold_err_warm = compile_file(&main_cold, &cold_auto_opts)
        .expect_err("warm cached dev build must still reject private mod item with E0265");
    assert!(
        cold_err_warm.iter().any(|d| d.code == "E0265"),
        "expected E0265 on repeated warm cached build, got {:?}",
        cold_err_warm
    );
    let _ = std::fs::remove_dir_all(&dir_cold);

    // 2. Warm cached build after removing `pub` must reject with E0265 instead of reusing cache
    let dir_warm = make_temp_dir("inc_dev_vis_warm");
    let cache_warm = dir_warm.join(".ichor-cache");
    let out_warm = dir_warm.join("app_warm");
    let helper_warm = dir_warm.join("helper.ichor");
    let main_warm = dir_warm.join("main.ichor");
    std::fs::write(&helper_warm, "pub fn secret_fn() -> i64 { 42 }\n").unwrap();
    std::fs::write(
        &main_warm,
        "mod helper;\nfn main() -> i64 { secret_fn() }\n",
    )
    .unwrap();

    let warm_opts = dev_cached_opts(out_warm.clone(), cache_warm.clone());
    compile_file(&main_warm, &warm_opts)
        .expect("initial cached dev build with pub fn should succeed");
    assert!(out_warm.exists());
    let _ = std::fs::remove_file(&out_warm);

    // Remove `pub` from helper.ichor and rebuild with warm cache
    std::fs::write(&helper_warm, "fn secret_fn() -> i64 { 42 }\n").unwrap();
    let warm_err = compile_file(&main_warm, &warm_opts)
        .expect_err("warm cached dev build must reject private mod item after removing pub");
    assert!(
        warm_err.iter().any(|d| d.code == "E0265"),
        "expected E0265 after removing pub on warm cache, got {:?}",
        warm_err
    );
    assert!(
        !out_warm.exists(),
        "stale cached binary must not be served after removing pub"
    );
    let _ = std::fs::remove_dir_all(&dir_warm);

    // 3. Whole-program fallback cached build (triggered by `static` item) must also reject E0265
    let dir_fb = make_temp_dir("inc_dev_vis_fallback");
    let cache_fb = dir_fb.join(".ichor-cache");
    let out_fb = dir_fb.join("app_fb");
    let helper_fb = dir_fb.join("helper.ichor");
    let main_fb = dir_fb.join("main.ichor");
    std::fs::write(
        &helper_fb,
        "pub static BASE: i64 = 10;\nfn secret_fn() -> i64 { BASE + 32 }\n",
    )
    .unwrap();
    std::fs::write(
        &main_fb,
        "mod helper;\nfn main() -> i64 { secret_fn() }\n",
    )
    .unwrap();

    let fb_opts = dev_cached_opts(out_fb.clone(), cache_fb.clone());
    let fb_err_cold = compile_file(&main_fb, &fb_opts)
        .expect_err("cold whole-program fallback cached build must reject private mod item");
    assert!(
        fb_err_cold.iter().any(|d| d.code == "E0265"),
        "expected E0265 on cold fallback cached build, got {:?}",
        fb_err_cold
    );
    let fb_err_warm = compile_file(&main_fb, &fb_opts)
        .expect_err("warm whole-program fallback cached build must reject private mod item");
    assert!(
        fb_err_warm.iter().any(|d| d.code == "E0265"),
        "expected E0265 on warm fallback cached build, got {:?}",
        fb_err_warm
    );
    assert!(
        !out_fb.exists(),
        "output binary must not be emitted on fallback E0265 failure"
    );
    let _ = std::fs::remove_dir_all(&dir_fb);
}

#[test]
fn parallel_impl_method_typechecking_is_deterministic_across_100_methods() {
    let mut src = String::from("struct Counter { val: i64 }\nimpl Counter {\n");
    for i in 0..100 {
        if i % 25 == 0 {
            // Intentional type mismatch (returns bool instead of i64)
            src.push_str(&format!("    fn m{}(&self) -> i64 {{ true }}\n", i));
        } else {
            src.push_str(&format!(
                "    fn m{}(&self, x: i64) -> i64 {{ self.val + x + {} }}\n",
                i, i
            ));
        }
    }
    src.push_str("}\nfn main() -> i64 { 0 }\n");

    let tokens = ichor_lexer::lex(&src).expect("lex");
    let prog = ichor_parser::parse_with_module_id(&tokens, ichor_ast::ModuleId(7)).expect("parse");

    let (typed1, diags1) = ichor_typeck::check_program_lossy(&prog);
    let (typed2, diags2) = ichor_typeck::check_program_lossy(&prog);

    assert_eq!(diags1.len(), 4, "expected 4 deterministic errors: {:?}", diags1);
    assert_eq!(diags1, diags2, "parallel impl method diagnostics must be deterministic");
    // Verify monotonic span ordering across parallel chunks
    for pair in diags1.windows(2) {
        assert!(
            pair[0].span.start < pair[1].span.start,
            "diagnostics not in deterministic source order: {:?} vs {:?}",
            pair[0],
            pair[1]
        );
    }
    assert!(
        !typed1.expr_types.is_empty(),
        "expected expr_types populated for parallel impl methods"
    );
    assert!(
        typed1
            .expr_types
            .keys()
            .all(|(mid, _)| *mid == ichor_ast::ModuleId(7) || *mid == ichor_ast::ModuleId::SYNTHETIC),
        "all expr_types keys must carry ModuleId(7) or ModuleId::SYNTHETIC"
    );
    assert_eq!(typed1.expr_types.len(), typed2.expr_types.len());

    // Also verify two separately parsed modules keep distinct ModuleId keys with overlapping LocalExprId(0..)
    let t_a = ichor_lexer::lex("fn helper(x: i64) -> i64 { x + 1 }").expect("lex a");
    let t_b = ichor_lexer::lex("fn main() -> i64 { helper(41) }").expect("lex b");
    let p_a = ichor_parser::parse_with_module_id(&t_a, ichor_ast::ModuleId(7)).expect("parse a");
    let p_b = ichor_parser::parse_with_module_id(&t_b, ichor_ast::ModuleId(8)).expect("parse b");
    let mut combined = ichor_ast::Program { items: p_a.items };
    combined.items.extend(p_b.items);
    let (typed_ab, diags_ab) = ichor_typeck::check_program_lossy(&combined);
    assert!(diags_ab.is_empty(), "unexpected errors: {:?}", diags_ab);
    assert!(typed_ab
        .expr_types
        .keys()
        .any(|(mid, _)| *mid == ichor_ast::ModuleId(7)));
    assert!(typed_ab
        .expr_types
        .keys()
        .any(|(mid, _)| *mid == ichor_ast::ModuleId(8)));
}

#[test]
fn prune_cache_dir_evicts_oldest_bin_and_obj_files_while_preserving_protected_and_query_cache() {
    use std::time::{Duration, SystemTime};

    let dir = make_temp_dir("prune_lru");
    let cache_dir = dir.join(".ichor-cache");
    let objects_dir = cache_dir.join("objects");
    std::fs::create_dir_all(&objects_dir).unwrap();

    let query_cache = cache_dir.join(CACHE_FILENAME);
    let tmp_file = cache_dir.join(".in_progress.bin.1234.tmp");
    let old_bin = cache_dir.join("0000000000000001.bin");
    let mid_obj = objects_dir.join("0000000000000002.o");
    let new_bin = cache_dir.join("0000000000000003.bin");
    let active_obj = objects_dir.join("0000000000000004.o");

    let base = SystemTime::now() - Duration::from_secs(600);
    let write_with_age = |path: &Path, size: usize, offset_secs: u64| {
        std::fs::write(path, vec![0xABu8; size]).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(base + Duration::from_secs(offset_secs))
            .unwrap();
    };

    // query-cache.bin and temp file must never be evicted
    write_with_age(&query_cache, 4096, 1);
    write_with_age(&tmp_file, 4096, 2);

    // 4 artifacts of 1000 bytes each; active_obj is oldest mtime among them but protected!
    write_with_age(&active_obj, 1000, 10);
    write_with_age(&old_bin, 1000, 20);
    write_with_age(&mid_obj, 1000, 30);
    write_with_age(&new_bin, 1000, 40);

    // Tight byte cap of 2200 bytes: total is 4000 bytes -> must evict oldest evictable files
    // (old_bin and mid_obj), keeping active_obj (protected), new_bin (newest), query-cache.bin,
    // and the temporary .*.tmp file.
    prune_cache_dir(&cache_dir, std::slice::from_ref(&active_obj), 2200, 512);

    assert!(query_cache.exists(), "query-cache.bin must be preserved");
    assert!(tmp_file.exists(), "temporary .*.tmp file must be preserved");
    assert!(
        active_obj.exists(),
        "protected active artifact must be preserved even if oldest"
    );
    assert!(
        new_bin.exists(),
        "newest artifact within byte cap must be preserved"
    );
    assert!(!old_bin.exists(), "oldest evictable .bin should be evicted");
    assert!(
        !mid_obj.exists(),
        "second-oldest evictable .o should be evicted to satisfy byte cap"
    );

    // Entry-count cap test: max_entries = 1 with active_obj protected must evict new_bin too
    prune_cache_dir(&cache_dir, std::slice::from_ref(&active_obj), 1024 * 1024, 1);
    assert!(active_obj.exists(), "protected artifact must remain");
    assert!(
        !new_bin.exists(),
        "remaining evictable .bin should be evicted under max_entries = 1"
    );
    assert!(query_cache.exists(), "query-cache.bin must still remain");

    // Pruning a non-existent directory must be a benign no-op
    prune_cache_dir(&dir.join("does_not_exist"), &[], 1024, 10);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_cranelift_builds_stay_bounded_with_prune_cache_dir() {
    let dir = make_temp_dir("prune_after_incremental_builds");
    let mod_a = dir.join("mod_a.ichor");
    let main_f = dir.join("main.ichor");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_bounded");

    std::fs::write(&mod_a, "fn val() -> i64 { return 1; }\n").unwrap();
    std::fs::write(
        &main_f,
        "import mod_a;\nfn main() { println_i64(val()); }\n",
    )
    .unwrap();

    // Perform 3 incremental Cranelift builds with edits so multiple .bin and .o files accumulate
    for v in 1..=3 {
        std::fs::write(&mod_a, format!("fn val() -> i64 {{ return {}; }}\n", v)).unwrap();
        let opts = CompileOptions {
            backend: Backend::Cranelift,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(out_bin.clone()),
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };
        compile_file(&main_f, &opts).expect("incremental cranelift build should succeed");
        assert_eq!(run_binary_stdout(&out_bin), v.to_string());
    }

    let count_artifacts = |root: &Path| -> (usize, u64) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        for (sub, ext) in [(root.to_path_buf(), "bin"), (root.join("objects"), "o")] {
            if let Ok(rd) = std::fs::read_dir(sub) {
                for e in rd.flatten() {
                    let p = e.path();
                    let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if name == CACHE_FILENAME {
                        continue;
                    }
                    if p.extension().and_then(|e| e.to_str()) == Some(ext) {
                        if let Ok(m) = std::fs::metadata(&p) {
                            if m.is_file() {
                                count += 1;
                                bytes += m.len();
                            }
                        }
                    }
                }
            }
        }
        (count, bytes)
    };

    let (before_count, before_bytes) = count_artifacts(&cache_dir);
    assert!(
        before_count >= 4,
        "expected multiple cached .bin/.o artifacts before pruning, got {}",
        before_count
    );
    assert!(cache_dir.join(CACHE_FILENAME).exists());

    // Prune down to a tight cap (at most 2 entries and half the accumulated bytes)
    let tight_cap = before_bytes / 2;
    prune_cache_dir(&cache_dir, &[], tight_cap, 2);

    let (after_count, after_bytes) = count_artifacts(&cache_dir);
    assert!(
        after_count <= 2 && after_bytes <= tight_cap,
        "expected cache bounded to <= 2 entries and <= {} bytes, got {} entries / {} bytes",
        tight_cap,
        after_count,
        after_bytes
    );
    assert!(
        cache_dir.join(CACHE_FILENAME).exists(),
        "query-cache.bin must survive pruning"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forty_module_string_literal_hybrid_dev_build_caches_39_modules_and_saves_query_cache() {
    let dir = make_temp_dir("40m_hybrid_str_dev");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_40m_str");

    // Generate 40 modules (m0..m39) with 15 functions each (600 functions total).
    // m0..m38 are Cranelift-compatible; m39 contains a string literal (compiled via C).
    let mut imports = Vec::new();
    let mut calls = Vec::new();
    for m in 0..40usize {
        let mut src = String::new();
        if m == 39 {
            for f in 0..14usize {
                src.push_str(&format!(
                    "fn m{m}_f{f}(x: i64) -> i64 {{ return x + {}; }}\n",
                    m + f
                ));
            }
            src.push_str(
                "fn m39_f14(x: i64) -> i64 {\n\
                 \tprintln(\"hello_v1\");\n\
                 \treturn x + 53;\n\
                 }\n",
            );
        } else {
            for f in 0..15usize {
                src.push_str(&format!(
                    "fn m{m}_f{f}(x: i64) -> i64 {{ return x + {}; }}\n",
                    m + f
                ));
            }
        }
        std::fs::write(dir.join(format!("m{m}.ichor")), src).unwrap();
        imports.push(format!("import m{m};"));
        calls.push(format!("    acc = acc + m{m}_f14(1);"));
    }

    let main_f = dir.join("main.ichor");
    std::fs::write(
        &main_f,
        format!(
            "{}\nfn main() {{\n    let mut acc = 0;\n{}\n    println_i64(acc);\n}}\n",
            imports.join("\n"),
            calls.join("\n")
        ),
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Cold build
    let res1 = compile_file(&main_f, &opts).expect("cold 40m hybrid dev build should succeed");
    assert!(
        cache_dir.join(CACHE_FILENAME).exists(),
        "query-cache.bin must be written on cold hybrid dev build"
    );
    let expected_sum: i64 = (0..40i64).map(|m| 1 + m + 14).sum();
    assert_eq!(
        run_binary_stdout(&out_bin),
        format!("hello_v1\n{}", expected_sum)
    );
    assert_eq!(res1.timings.modules_cached, 0);
    assert_eq!(res1.timings.modules_recompiled, 41);

    // Edit one line inside m39.ichor's string-literal function
    let mut m39_src = String::new();
    for f in 0..14usize {
        m39_src.push_str(&format!(
            "fn m39_f{f}(x: i64) -> i64 {{ return x + {}; }}\n",
            39 + f
        ));
    }
    m39_src.push_str(
        "fn m39_f14(x: i64) -> i64 {\n\
         \tprintln(\"hello_v2\");\n\
         \treturn x + 153;\n\
         }\n",
    );
    std::fs::write(dir.join("m39.ichor"), m39_src).unwrap();

    // Warm build must reuse at least 39 cached modules (m0..m38 + main.ichor)
    let res2 = compile_file(&main_f, &opts).expect("warm 40m hybrid dev build should succeed");
    assert!(
        cache_dir.join(CACHE_FILENAME).exists(),
        "query-cache.bin must be persisted on warm hybrid dev build"
    );
    assert!(
        res2.timings.modules_cached >= 39,
        "expected at least 39 cached modules on single-line m39 edit, got cached={} recompiled={}",
        res2.timings.modules_cached,
        res2.timings.modules_recompiled
    );
    assert_eq!(
        res2.timings.modules_recompiled, 1,
        "expected only m39.ichor to be recompiled, got {}",
        res2.timings.modules_recompiled
    );
    assert_eq!(
        run_binary_stdout(&out_bin),
        format!("hello_v2\n{}", expected_sum + 100)
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hybrid_cranelift_and_c_objects_link_and_execute_across_normative_constructs() {
    let dir = make_temp_dir("hybrid_clif_c_link");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_hybrid");

    let math_f = dir.join("math_mod.ichor");
    let str_f = dir.join("str_mod.ichor");
    let enum_f = dir.join("enum_mod.ichor");
    let main_f = dir.join("main.ichor");

    // Pure Cranelift module
    std::fs::write(
        &math_f,
        "fn add_mul(a: i64, b: i64) -> i64 { return (a + b) * 3; }\n",
    )
    .unwrap();

    // Normative C-compiled module with string literal + for loop
    std::fs::write(
        &str_f,
        "fn greet_and_sum(n: i64) -> i64 {\n\
         \tprintln(\"hybrid_v1\");\n\
         \tlet mut s = 0;\n\
         \tfor i in 0..n {\n\
         \t\ts = s + i;\n\
         \t}\n\
         \treturn s;\n\
         }\n",
    )
    .unwrap();

    // Normative C-compiled module with enum + match
    std::fs::write(
        &enum_f,
        "enum Mode { Fast, Safe }\n\
         fn mode_bonus(flag: i64) -> i64 {\n\
         \tlet m = if flag == 0 { Mode::Fast } else { Mode::Safe };\n\
         \tmatch m {\n\
         \t\tMode::Fast => { return 10; }\n\
         \t\tMode::Safe => { return 20; }\n\
         \t}\n\
         }\n",
    )
    .unwrap();

    // Entry module calling both Cranelift and C modules
    std::fs::write(
        &main_f,
        "import math_mod;\n\
         import str_mod;\n\
         import enum_mod;\n\
         fn main() {\n\
         \tlet a = add_mul(2, 5);\n\
         \tlet b = greet_and_sum(5);\n\
         \tlet c = mode_bonus(1);\n\
         \tprintln_i64(a + b + c);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    let res1 = compile_file(&main_f, &opts).expect("cold hybrid link build should succeed");
    assert_eq!(res1.timings.modules_recompiled, 4);
    // add_mul(2, 5) = 21, greet_and_sum(5) = 0+1+2+3+4 = 10, mode_bonus(1) = 20 => 51
    assert_eq!(run_binary_stdout(&out_bin), "hybrid_v1\n51");

    // Edit only str_mod.ichor; math_mod, enum_mod, and main must stay cached
    std::fs::write(
        &str_f,
        "fn greet_and_sum(n: i64) -> i64 {\n\
         \tprintln(\"hybrid_v2\");\n\
         \tlet mut s = 100;\n\
         \tfor i in 0..n {\n\
         \t\ts = s + i;\n\
         \t}\n\
         \treturn s;\n\
         }\n",
    )
    .unwrap();

    let res2 = compile_file(&main_f, &opts).expect("warm hybrid link build should succeed");
    assert_eq!(res2.timings.modules_cached, 3);
    assert_eq!(res2.timings.modules_recompiled, 1);
    assert_eq!(run_binary_stdout(&out_bin), "hybrid_v2\n151");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forty_module_struct_and_impl_warm_check_reparses_only_edited_module() {
    let dir = make_temp_dir("40m_struct_impl_check");
    let cache_dir = dir.join(".ichor-cache");

    let mut imports = Vec::new();
    let mut calls = Vec::new();
    for m in 0..39usize {
        let mut src = String::new();
        for f in 0..15usize {
            src.push_str(&format!(
                "fn m{m}_f{f}(x: i64) -> i64 {{ return x + {}; }}\n",
                m + f
            ));
        }
        std::fs::write(dir.join(format!("m{m}.ichor")), src).unwrap();
        imports.push(format!("import m{m};"));
        calls.push(format!("    acc = acc + m{m}_f0(1);"));
    }

    // m39 defines a struct, a non-generic trait, and impl blocks
    let m39_f = dir.join("m39.ichor");
    std::fs::write(
        &m39_f,
        "trait Scorable {\n\
         \tfn score(&self) -> i64;\n\
         }\n\
         struct Metric {\n\
         \tbase: i64,\n\
         \tweight: i64,\n\
         }\n\
         impl Metric {\n\
         \tfn doubled(&self) -> i64 {\n\
         \t\treturn self.base * 2;\n\
         \t}\n\
         }\n\
         impl Scorable for Metric {\n\
         \tfn score(&self) -> i64 {\n\
         \t\treturn self.base * self.weight;\n\
         \t}\n\
         }\n",
    )
    .unwrap();
    imports.push("import m39;".to_string());

    let main_f = dir.join("main.ichor");
    std::fs::write(
        &main_f,
        format!(
            "{}\nfn main() {{\n    let mut acc = 0;\n{}\n    let m = Metric {{ base: 3, weight: 7 }};\n    acc = acc + m.doubled() + m.score();\n    println_i64(acc);\n}}\n",
            imports.join("\n"),
            calls.join("\n")
        ),
    )
    .unwrap();

    // Cold check primes query-cache.bin
    let out1 = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
    assert!(cache_dir.join(CACHE_FILENAME).exists());

    // Edit only the method body in m39.ichor
    std::fs::write(
        &m39_f,
        "trait Scorable {\n\
         \tfn score(&self) -> i64;\n\
         }\n\
         struct Metric {\n\
         \tbase: i64,\n\
         \tweight: i64,\n\
         }\n\
         impl Metric {\n\
         \tfn doubled(&self) -> i64 {\n\
         \t\treturn self.base * 3;\n\
         \t}\n\
         }\n\
         impl Scorable for Metric {\n\
         \tfn score(&self) -> i64 {\n\
         \t\treturn self.base * self.weight + 1;\n\
         \t}\n\
         }\n",
    )
    .unwrap();

    // Warm check must load from disk cache and re-parse ONLY m39.ichor
    let out2 = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
    assert!(
        out2.stats.disk_cache_loaded,
        "warm check must load query-cache.bin"
    );
    assert_eq!(
        out2.stats.reexecuted_parses().len(),
        1,
        "expected only 1 re-parsed module (m39.ichor), got {:?}",
        out2.stats.reexecuted_parses()
    );

    // Also verify an error inside an impl method body is caught incrementally
    std::fs::write(
        &m39_f,
        "trait Scorable {\n\
         \tfn score(self) -> i64;\n\
         }\n\
         struct Metric {\n\
         \tbase: i64,\n\
         \tweight: i64,\n\
         }\n\
         impl Metric {\n\
         \tfn doubled(self) -> i64 {\n\
         \t\treturn true;\n\
         \t}\n\
         }\n\
         impl Scorable for Metric {\n\
         \tfn score(self) -> i64 {\n\
         \t\treturn self.base * self.weight;\n\
         \t}\n\
         }\n",
    )
    .unwrap();

    let out_err = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(
        out_err.diagnostics.iter().any(|d| d.code == "E0203"),
        "expected E0203 return type mismatch inside impl method body, got {:?}",
        out_err.diagnostics
    );
    assert_eq!(
        out_err.stats.reexecuted_parses().len(),
        1,
        "only m39.ichor should be re-parsed on impl method error edit"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn manifest_capability_check_uses_cached_summaries_without_parsing_green_modules() {
    let dir = make_temp_dir("manifest_summary_caps");
    let cache_dir = dir.join(".ichor-cache");
    let src_dir = dir.join("src");
    let dep_src_dir = dir.join("deps/ffi_dep/src");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dep_src_dir).unwrap();

    // Manifest with a third-party dependency granted NO ffi/unsafe capabilities
    std::fs::write(
        dir.join("ichor.toml"),
        "[package]\nname = \"cap_demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nffi_dep = { path = \"deps/ffi_dep\" }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("deps/ffi_dep/ichor.toml"),
        "[package]\nname = \"ffi_dep\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();

    // 4 clean helper modules + 1 dependency module with capability violations (unsafe + extern)
    for i in 0..4usize {
        std::fs::write(
            src_dir.join(format!("h{i}.ichor")),
            format!("fn h{i}_val(x: i64) -> i64 {{ return x + {i}; }}\n"),
        )
        .unwrap();
    }
    std::fs::write(
        dep_src_dir.join("lib.ichor"),
        // SAFETY-REVIEW: negative Ichor test fixture verifying E0501/E0502 rejects ungranted dependency FFI/unsafe
        "extern \"C\" fn c_exit(code: i32);\n\
         pub fn run_bad() {\n\
         \tunsafe { c_exit(0); }\n\
         }\n",
    )
    .unwrap();

    let main_f = src_dir.join("main.ichor");
    std::fs::write(
        &main_f,
        "import h0;\nimport h1;\nimport h2;\nimport h3;\nimport ffi_dep;\n\
         fn main() {\n\
         \tlet s = h0_val(1) + h1_val(2) + h2_val(3) + h3_val(4);\n\
         \tprintln_i64(s);\n\
         }\n",
    )
    .unwrap();

    // Step 1: With ffi_dep granted unsafe + ffi, verify warm check does NOT re-parse green modules.
    std::fs::write(
        dir.join("ichor.toml"),
        "[package]\nname = \"cap_demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nffi_dep = { path = \"deps/ffi_dep\", unsafe = true, allow_ffi = true }\n",
    )
    .unwrap();
    let (_t1, stats1) = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect("manifest check with granted capabilities should pass");
    assert!(stats1.executed > 0);
    assert!(cache_dir.join(CACHE_FILENAME).exists());

    // Warm zero-change check must NOT re-parse any green module (parse_us == 0)
    let (t2, stats2) = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect("warm manifest check with granted capabilities should pass");
    assert!(stats2.disk_cache_loaded);
    assert_eq!(
        t2.parse_us, 0,
        "green modules must not be parsed during warm manifest capability check"
    );
    assert!(
        stats2.reexecuted_parses().is_empty(),
        "expected zero re-executed parses on warm manifest check, got {:?}",
        stats2.reexecuted_parses()
    );

    // Edit only h0.ichor: only h0.ichor is re-parsed; ffi_dep and h1..h3 stay green
    std::fs::write(
        src_dir.join("h0.ichor"),
        "fn h0_val(x: i64) -> i64 { return x + 42; }\n",
    )
    .unwrap();
    let (_t3, stats3) = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect("warm manifest check after clean helper edit should pass");
    assert_eq!(
        stats3.reexecuted_parses().len(),
        1,
        "expected only h0.ichor to be re-parsed, got {:?}",
        stats3.reexecuted_parses()
    );

    // Step 2: Revoke ffi + unsafe in ichor.toml without touching any .ichor files.
    // Warm cached check must report the exact same E0501/E0502 diagnostics from cached summaries!
    std::fs::write(
        dir.join("ichor.toml"),
        "[package]\nname = \"cap_demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nffi_dep = { path = \"deps/ffi_dep\" }\n",
    )
    .unwrap();

    let clean_errs = check_file_with_cache(&main_f, None, &CheckOptions::default())
        .expect_err("uncached check without ffi/unsafe grants must fail");
    let mut clean_codes: Vec<String> = clean_errs.iter().map(|d| d.code.to_string()).collect();
    clean_codes.sort();
    assert!(
        clean_codes.iter().any(|c| c == "E0506" || c == "E0507"),
        "expected capability diagnostics E0506/E0507, got {:?}",
        clean_errs
    );

    let cached_errs = check_file_with_cache(&main_f, Some(&cache_dir), &CheckOptions::default())
        .expect_err("warm cached check without ffi/unsafe grants must fail");
    let mut cached_codes: Vec<String> = cached_errs.iter().map(|d| d.code.to_string()).collect();
    cached_codes.sort();
    assert_eq!(
        cached_codes, clean_codes,
        "cached summary capability diagnostics must match clean check"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_dev_build_saves_query_cache_on_whole_program_fallback() {
    let dir = make_temp_dir("dev_fallback_saves_cache");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_fallback");
    let main_f = dir.join("main.ichor");

    // Generic function forces whole-program lowering fallback in try_compile_incremental_dev
    std::fs::write(
        &main_f,
        "fn id<T>(x: T) -> T { return x; }\n\
         fn main() {\n\
         \tlet v = id::<i64>(77);\n\
         \tprintln_i64(v);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    let res = compile_file(&main_f, &opts).expect("dev build with generic fallback should succeed");
    assert_eq!(run_binary_stdout(&out_bin), "77");
    assert_eq!(
        res.timings.modules_cached, 0,
        "generic project should fall back to whole-program compilation"
    );
    assert!(
        cache_dir.join(CACHE_FILENAME).exists(),
        "query-cache.bin must still be saved when try_compile_incremental_dev falls back"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn low_ichor_cache_max_bytes_triggers_immediate_eviction_on_incremental_build() {
    let dir = make_temp_dir("low_max_bytes_prune");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_low_cap");
    let main_f = dir.join("main.ichor");

    std::fs::create_dir_all(&cache_dir).unwrap();
    // Seed old unreferenced cache artifacts that exceed a tiny byte budget
    let stale1 = cache_dir.join("stale_old_1.bin");
    let stale2 = cache_dir.join("stale_old_2.bin");
    std::fs::write(&stale1, vec![0xAAu8; 4096]).unwrap();
    std::fs::write(&stale2, vec![0xBBu8; 4096]).unwrap();
    let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(300);
    for p in [&stale1, &stale2] {
        let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.set_modified(old_time).unwrap();
    }

    std::fs::write(
        &main_f,
        "fn helper(x: i64) -> i64 { return x + 1; }\n\
         fn main() { println_i64(helper(9)); }\n",
    )
    .unwrap();

    // Verify budgeted pruning evicts stale artifacts immediately when max_bytes is tiny
    let protected = vec![cache_dir.join(CACHE_FILENAME)];
    prune_cache_dir(&cache_dir, &protected, 64, 1024);
    assert!(
        !stale1.exists() && !stale2.exists(),
        "stale cache files must be evicted immediately when total exceeds low max_bytes"
    );

    // Also verify end-to-end compile succeeds and preserves query-index.bin
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };
    let _res = compile_file(&main_f, &opts).expect("incremental build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), "10");
    assert!(cache_dir.join(CACHE_FILENAME).exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn incremental_native_recovers_from_corrupt_module_shard() {
    let dir = make_temp_dir("native_corrupt_shard");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_shard_recover");
    let mod_a = dir.join("mod_a.ichor");
    let mod_b = dir.join("mod_b.ichor");
    let main_f = dir.join("main.ichor");

    std::fs::write(&mod_a, "fn fa(x: i64) -> i64 { return x + 10; }\n").unwrap();
    std::fs::write(&mod_b, "fn fb(x: i64) -> i64 { return x + 20; }\n").unwrap();
    std::fs::write(
        &main_f,
        "import mod_a;\nimport mod_b;\nfn main() { println_i64(fa(1) + fb(2)); }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    let res1 = compile_file(&main_f, &opts).expect("cold build should succeed");
    assert_eq!(res1.timings.modules_recompiled, 3);
    assert_eq!(run_binary_stdout(&out_bin), "33");

    // Corrupt every shard file in query-modules/
    let shards_dir = cache_dir.join("query-modules");
    assert!(shards_dir.is_dir(), "query-modules dir must exist");
    let mut corrupted = 0usize;
    for entry in std::fs::read_dir(&shards_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.extension().and_then(|e| e.to_str()) == Some("bin") {
            std::fs::write(&p, b"BAD_SHARD_DATA").unwrap();
            corrupted += 1;
        }
    }
    assert_eq!(corrupted, 3);

    // Edit mod_a and rebuild — must recover cleanly and produce updated binary
    std::fs::write(&mod_a, "fn fa(x: i64) -> i64 { return x + 100; }\n").unwrap();
    let res2 = compile_file(&main_f, &opts).expect("warm build after shard corruption must recover");
    assert_eq!(run_binary_stdout(&out_bin), "123");
    assert!(
        res2.timings.modules_cached >= 2,
        "unchanged .nat modules should still be reused"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ten_module_normative_impl_trait_generic_in_mod9_only_rebuilds_edited_mod0() {
    let dir = make_temp_dir("ten_mod_normative_mod9");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_10m_norm");
    let out_uncached = dir.join("app_10m_norm_uncached");

    for i in 0..9 {
        let p = dir.join(format!("mod_{}.ichor", i));
        let body = format!(
            "fn f_{}(x: i64) -> i64 {{\n\treturn x + {};\n}}\n",
            i,
            i + 1
        );
        std::fs::write(&p, body).unwrap();
    }

    // mod_9 contains a trait with a default method, an impl block, and a generic function
    let mod_9 = dir.join("mod_9.ichor");
    std::fs::write(
        &mod_9,
        "trait Scorer {\n\
         \tfn base(&self) -> i64;\n\
         \tfn score(&self) -> i64 { return self.base() + 10; }\n\
         }\n\
         struct Item { v: i64 }\n\
         impl Scorer for Item {\n\
         \tfn base(&self) -> i64 { return self.v; }\n\
         }\n\
         fn identity<T>(x: T) -> T { return x; }\n\
         fn f_9(x: i64) -> i64 {\n\
         \tlet it = Item { v: identity::<i64>(x) };\n\
         \treturn it.score();\n\
         }\n",
    )
    .unwrap();

    let main_f = dir.join("main.ichor");
    let mut main_src = String::new();
    for i in 0..10 {
        main_src.push_str(&format!("import mod_{};\n", i));
    }
    main_src.push_str("fn main() {\n\tlet mut acc: i64 = 0;\n");
    for i in 0..10 {
        main_src.push_str(&format!("\tacc = f_{}(acc);\n", i));
    }
    main_src.push_str("\tprintln_i64(acc);\n}\n");
    std::fs::write(&main_f, &main_src).unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Cold build: 11 modules compiled, query-index.bin saved
    let res1 = compile_file(&main_f, &opts).expect("cold 10m normative dev build should succeed");
    assert!(!res1.timings.cache_hit);
    assert_eq!(res1.timings.modules_recompiled, 11);
    assert!(cache_dir.join(CACHE_FILENAME).exists());
    // sum(1..=9) = 45, plus 10 from Item::score() = 55
    assert_eq!(run_binary_stdout(&out_bin), "55");

    // Unchanged rebuild: full binary cache hit
    let res_hit = compile_file(&main_f, &opts).expect("unchanged rebuild should succeed");
    assert!(res_hit.timings.cache_hit, "unchanged second build must hit full-bin cache");
    assert_eq!(run_binary_stdout(&out_bin), "55");

    // Edit ONLY mod_0 function body
    let mod_0 = dir.join("mod_0.ichor");
    std::fs::write(&mod_0, "fn f_0(x: i64) -> i64 {\n\treturn x + 101;\n}\n").unwrap();

    // Verify frontend check only re-parses and re-checks mod_0 (NOT mod_9!)
    let check_out = check_file_incremental(&main_f, Some(&cache_dir), &CheckOptions::default());
    assert!(check_out.diagnostics.is_empty(), "{:?}", check_out.diagnostics);
    let mod_0_id = *check_out
        .module_ids
        .get(&std::fs::canonicalize(&mod_0).unwrap())
        .unwrap();
    assert_eq!(
        check_out.stats.reexecuted_parses(),
        vec![mod_0_id],
        "only mod_0 should be re-parsed"
    );
    assert!(
        check_out.stats.reexecuted_lowered_modules().is_empty(),
        "mod_9 (green) must not be re-lowered or re-typechecked: {:?}",
        check_out.stats.reexecuted_lowered_modules()
    );
    assert_eq!(
        check_out.stats.reexecuted_typecheck_fns(),
        vec![(mod_0_id, "f_0".to_string())],
        "only f_0 in mod_0 should be re-typechecked"
    );

    // Warm dev build after mod_0 body edit: ONLY mod_0 recompiled, 10 modules cached!
    let res2 = compile_file(&main_f, &opts).expect("warm 10m normative dev build should succeed");
    assert!(!res2.timings.cache_hit);
    assert_eq!(
        res2.timings.modules_recompiled, 1,
        "only mod_0 should be recompiled, got {}",
        res2.timings.modules_recompiled
    );
    assert_eq!(
        res2.timings.modules_cached, 10,
        "all 10 unchanged modules (including mod_9) must be reused from cache, got {}",
        res2.timings.modules_cached
    );
    let cached_stdout = run_binary_stdout(&out_bin);
    assert_eq!(cached_stdout, "155");

    // Verify semantic equivalence against uncached whole-program build
    let uncached_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_uncached.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_f, &uncached_opts).expect("uncached build should succeed");
    assert_eq!(cached_stdout, run_binary_stdout(&out_uncached));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cross_module_generic_specializations_deduplicate_cache_and_invalidate_on_template_edit() {
    let dir = make_temp_dir("cross_mod_generic_specs");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_specs");
    let out_uncached = dir.join("app_specs_uncached");

    let mod_gen = dir.join("mod_gen.ichor");
    let mod_a = dir.join("mod_a.ichor");
    let mod_b = dir.join("mod_b.ichor");
    let main_f = dir.join("main.ichor");

    std::fs::write(
        &mod_gen,
        "fn id<T>(x: T) -> T {\n\treturn x;\n}\n\
         struct Wrap<T> { val: T }\n\
         impl<T> Wrap<T> {\n\
         \tfn get(&self) -> T { return self.val; }\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        &mod_a,
        "import mod_gen;\n\
         fn use_a(x: i64) -> i64 {\n\
         \tlet w = Wrap::<i64> { val: id::<i64>(x) };\n\
         \treturn w.get() + 1;\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        &mod_b,
        "import mod_gen;\n\
         fn use_b(x: i64) -> i64 {\n\
         \tlet w = Wrap::<i64> { val: id::<i64>(x) };\n\
         \treturn w.get() + 2;\n\
         }\n",
    )
    .unwrap();
    std::fs::write(
        &main_f,
        "import mod_a;\nimport mod_b;\n\
         fn main() {\n\
         \tlet r = use_a(10) + use_b(20);\n\
         \tprintln_i64(r);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Cold build: both mod_a and mod_b instantiate id::<i64> and Wrap::<i64>::get without duplicate symbol errors!
    let res1 = compile_file(&main_f, &opts).expect("cold cross-module generic build should succeed");
    assert_eq!(res1.timings.modules_recompiled, 4);
    assert_eq!(run_binary_stdout(&out_bin), "33");

    // Verify deduplicated spec_*.o files were created in .ichor-cache/objects/
    let spec_files: Vec<PathBuf> = std::fs::read_dir(cache_dir.join("objects"))
        .unwrap()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("spec_") && n.ends_with(".o"))
        })
        .collect();
    assert!(
        !spec_files.is_empty(),
        "expected cached specialization objects (spec_*.o) in .ichor-cache/objects/"
    );

    // Edit mod_a body only: mod_b, mod_gen, main stay cached (3 cached, 1 recompiled)
    std::fs::write(
        &mod_a,
        "import mod_gen;\n\
         fn use_a(x: i64) -> i64 {\n\
         \tlet w = Wrap::<i64> { val: id::<i64>(x) };\n\
         \treturn w.get() + 100;\n\
         }\n",
    )
    .unwrap();
    let res2 = compile_file(&main_f, &opts).expect("warm edit of mod_a should succeed");
    assert_eq!(res2.timings.modules_recompiled, 1);
    assert_eq!(res2.timings.modules_cached, 3);
    assert_eq!(run_binary_stdout(&out_bin), "132");

    // Edit generic template body in mod_gen: invalidates specialization cache key & dependents!
    std::fs::write(
        &mod_gen,
        "fn id<T>(x: T) -> T {\n\treturn x;\n}\n\
         struct Wrap<T> { val: T }\n\
         impl<T> Wrap<T> {\n\
         \tfn get(&self) -> T { let tmp = self.val; return tmp; }\n\
         }\n",
    )
    .unwrap();
    let res3 = compile_file(&main_f, &opts).expect("rebuild after generic template edit should succeed");
    assert!(!res3.timings.cache_hit);
    assert_eq!(run_binary_stdout(&out_bin), "132");

    // Equivalence with uncached build
    let uncached_opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_uncached.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_f, &uncached_opts).expect("uncached generic build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), run_binary_stdout(&out_uncached));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn forty_module_normative_const_enum_type_for_match_string_reuses_40_green_modules() {
    let dir = make_temp_dir("forty_mod_normative_all");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_40m_norm");
    let out_uncached = dir.join("app_40m_norm_uncached");

    for i in 0..40 {
        let p = dir.join(format!("mod_{}.ichor", i));
        let src = if i == 1 {
            // mod_1 exercises const, type alias, enum, for loop, match, and string literal
            "const BONUS: i64 = 7;\n\
             type Score = i64;\n\
             enum Mode { Flat, Boost(i64) }\n\
             fn m1_f0(x: Score) -> Score {\n\
             \tlet label = \"normative\";\n\
             \tlet _len = label.len();\n\
             \tlet mut sum: i64 = x;\n\
             \tfor k in 0..3 {\n\
             \t\tsum = sum + k;\n\
             \t}\n\
             \tlet mode = Mode::Boost(5);\n\
             \tlet extra: i64 = match mode {\n\
             \t\tMode::Flat => 0,\n\
             \t\tMode::Boost(b) => b,\n\
             \t};\n\
             \treturn sum + extra;\n\
             }\n"
            .to_string()
        } else {
            format!(
                "fn m{}_f0(x: i64) -> i64 {{\n\treturn x + 1;\n}}\n",
                i
            )
        };
        std::fs::write(&p, src).unwrap();
    }

    let main_f = dir.join("main.ichor");
    let mut main_src = String::new();
    for i in 0..40 {
        main_src.push_str(&format!("import mod_{};\n", i));
    }
    main_src.push_str("fn main() {\n\tlet mut acc: i64 = 0;\n");
    for i in 0..40 {
        main_src.push_str(&format!("\tacc = m{}_f0(acc);\n", i));
    }
    main_src.push_str("\tprintln_i64(acc);\n}\n");
    std::fs::write(&main_f, &main_src).unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Cold build: 41 modules compiled, query-cache.bin created
    let res1 = compile_file(&main_f, &opts).expect("cold 40m normative build should succeed");
    assert!(!res1.timings.cache_hit);
    assert_eq!(res1.timings.modules_recompiled, 41);
    assert!(cache_dir.join(CACHE_FILENAME).exists());
    // 39 modules add 1 each = 39; mod_1 adds (0+1+2) + 5 = 8; total = 47
    assert_eq!(run_binary_stdout(&out_bin), "47");

    // Unchanged rebuild: full binary cache hit
    let res_hit = compile_file(&main_f, &opts).expect("unchanged 40m rebuild should succeed");
    assert!(res_hit.timings.cache_hit);

    // Edit ONLY mod_0 body: 40 green modules (including mod_1!) reused from cache
    std::fs::write(
        dir.join("mod_0.ichor"),
        "fn m0_f0(x: i64) -> i64 {\n\treturn x + 100;\n}\n",
    )
    .unwrap();
    let res2 = compile_file(&main_f, &opts).expect("warm 40m normative build should succeed");
    assert!(!res2.timings.cache_hit);
    assert_eq!(
        res2.timings.modules_recompiled, 1,
        "only mod_0 should recompile"
    );
    assert_eq!(
        res2.timings.modules_cached, 40,
        "all 40 green modules (including mod_1) must be reused from cache"
    );
    assert_eq!(run_binary_stdout(&out_bin), "146");

    // Verify equivalence with uncached build
    let uncached_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_uncached.clone()),
        cache_dir: None,
        ..Default::default()
    };
    compile_file(&main_f, &uncached_opts).expect("uncached 40m normative build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), run_binary_stdout(&out_uncached));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unified_full_bin_cache_key_hits_on_unchanged_whole_program_fallback_build() {
    let dir = make_temp_dir("unified_fallback_bin_hit");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_static_fallback");
    let main_f = dir.join("main.ichor");

    // `static` triggers has_non_cranelift_signatures -> whole-program fallback
    std::fs::write(
        &main_f,
        "static COUNTER: i64 = 42;\n\
         fn main() {\n\
         \tprintln_i64(COUNTER);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Build 1: falls back to whole-program, saves both query-index.bin AND unified full-bin cache
    let res1 = compile_file(&main_f, &opts).expect("cold static fallback build should succeed");
    assert!(!res1.timings.cache_hit);
    assert_eq!(run_binary_stdout(&out_bin), "42");
    assert!(cache_dir.join(CACHE_FILENAME).exists());

    // Build 2 (unchanged): MUST hit the unified full-binary cache (cache_hit == true)!
    let res2 = compile_file(&main_f, &opts).expect("unchanged second static build should succeed");
    assert!(
        res2.timings.cache_hit,
        "second unchanged build after whole-program fallback must return full binary cache hit"
    );
    assert_eq!(run_binary_stdout(&out_bin), "42");

    let _ = std::fs::remove_dir_all(&dir);
}

fn run_binary_exit_code(bin: &Path) -> i32 {
    let out = Command::new(bin)
        .output_retry()
        .expect("failed to execute compiled binary");
    out.status
        .code()
        .expect("binary terminated by signal instead of exiting cleanly")
}

#[test]
fn incremental_normative_edit_recompiles_aggregate_boundary_module_with_c_abi() {
    let dir = make_temp_dir("inc_normative_agg_abi");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_norm_abi");
    let lib_f = dir.join("lib.ichor");
    let main_f = dir.join("main.ichor");

    std::fs::write(
        &lib_f,
        "struct Pair {\n\
         \ta: i64,\n\
         \tb: i64,\n\
         }\n\
         fn make_pair(x: i64, y: i64) -> Pair {\n\
         \treturn Pair { a: x, b: y };\n\
         }\n\
         fn sum_pair(p: Pair) -> i64 {\n\
         \treturn p.a + p.b;\n\
         }\n",
    )
    .unwrap();

    std::fs::write(
        &main_f,
        "import lib;\n\
         fn main() -> i64 {\n\
         \tlet p = make_pair(14, 17);\n\
         \treturn sum_pair(p);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Build 1: warm pure-Cranelift cached build
    let res1 = compile_file(&main_f, &opts).expect("initial pure-Cranelift build should succeed");
    assert!(!res1.timings.cache_hit);
    assert_eq!(run_binary_exit_code(&out_bin), 31);

    // Build 2: add a normative declaration (`type MyInt = i64;`) to `main.ichor`.
    // Untouched `lib.ichor` must miss its stale Cranelift object key and recompile under C ABI.
    std::fs::write(
        &main_f,
        "import lib;\n\
         type MyInt = i64;\n\
         fn main() -> MyInt {\n\
         \tlet p = make_pair(14, 17);\n\
         \treturn sum_pair(p);\n\
         }\n",
    )
    .unwrap();

    let res2 = compile_file(&main_f, &opts)
        .expect("incremental build after adding normative declaration should succeed");
    assert!(!res2.timings.cache_hit);
    assert_eq!(
        run_binary_exit_code(&out_bin),
        31,
        "binary after incremental normative edit must exit with 31 (no SIGSEGV / ABI mismatch)"
    );

    // Build 3: subsequent edit to `main.ichor` while still normative reuses cached C object for `lib.ichor`
    std::fs::write(
        &main_f,
        "import lib;\n\
         type MyInt = i64;\n\
         fn main() -> MyInt {\n\
         \tlet p = make_pair(15, 16);\n\
         \treturn sum_pair(p);\n\
         }\n",
    )
    .unwrap();

    let res3 = compile_file(&main_f, &opts)
        .expect("subsequent normative incremental edit should succeed");
    assert!(!res3.timings.cache_hit);
    assert_eq!(
        res3.timings.modules_cached, 1,
        "lib.ichor C object should be reused from cache"
    );
    assert_eq!(
        res3.timings.modules_recompiled, 1,
        "only main.ichor should recompile"
    );
    assert_eq!(run_binary_exit_code(&out_bin), 31);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cold_mem_alloc_in_library_module_uses_uniform_c_abi_across_struct_boundary() {
    let dir = make_temp_dir("cold_mem_alloc_agg_abi");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_mem_alloc_abi");
    let lib_f = dir.join("lib.ichor");
    let main_f = dir.join("main.ichor");

    std::fs::write(
        &lib_f,
        "struct Pair {\n\
         \ta: i64,\n\
         \tb: i64,\n\
         }\n\
         fn make_pair(x: i64, y: i64) -> Pair {\n\
         \t// SAFETY: Test allocates 16 bytes for two i64 values and frees them before returning.\n\
         \tlet buf = unsafe { mem_alloc(16, 8) };\n\
         \t// SAFETY: Writes and reads within the allocated buffer.\n\
         \tlet a = unsafe { mem_write_i64(buf, 0, x); mem_read_i64(buf, 0) };\n\
         \t// SAFETY: Writes and reads within the allocated buffer.\n\
         \tlet b = unsafe { mem_write_i64(buf, 8, y); mem_read_i64(buf, 8) };\n\
         \t// SAFETY: Frees `buf` with matching layout `(16, 8)`.\n\
         \tunsafe { mem_dealloc(buf, 16, 8); }\n\
         \treturn Pair { a: a, b: b };\n\
         }\n\
         fn sum_pair(p: Pair) -> i64 {\n\
         \treturn p.a + p.b;\n\
         }\n",
    )
    .unwrap();

    std::fs::write(
        &main_f,
        "import lib;\n\
         fn main() -> i64 {\n\
         \tlet p = make_pair(14, 17);\n\
         \treturn sum_pair(p);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    let res = compile_file(&main_f, &opts)
        .expect("cold mem_alloc build under --backend=cranelift --cache should succeed");
    assert!(!res.timings.cache_hit);
    assert_eq!(
        run_binary_exit_code(&out_bin),
        31,
        "cold mem_alloc library build must exit with 31 under uniform C ABI"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn late_c_fallback_escalates_hybrid_c_active_and_recompiles_aggregate_boundary() {
    let dir = make_temp_dir("late_c_fallback_agg_abi");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_late_c_abi");
    let lib_f = dir.join("lib.ichor");
    let util_f = dir.join("util.ichor");
    let helper_f = dir.join("helper.ichor");
    let main_f = dir.join("main.ichor");

    std::fs::write(
        &lib_f,
        "struct Pair {\n\
         \ta: i64,\n\
         \tb: i64,\n\
         }\n\
         fn make_pair(x: i64, y: i64) -> Pair {\n\
         \treturn Pair { a: x, b: y };\n\
         }\n\
         fn sum_pair(p: Pair) -> i64 {\n\
         \treturn p.a + p.b;\n\
         }\n",
    )
    .unwrap();

    std::fs::write(
        &util_f,
        "fn add_one(x: i64) -> i64 {\n\
         \treturn x + 1;\n\
         }\n",
    )
    .unwrap();

    std::fs::write(
        &helper_f,
        "fn helper_val(x: i64) -> i64 {\n\
         \treturn x;\n\
         }\n",
    )
    .unwrap();

    std::fs::write(
        &main_f,
        "import lib;\n\
         import util;\n\
         import helper;\n\
         fn main() -> i64 {\n\
         \tlet p = make_pair(add_one(13), helper_val(17));\n\
         \treturn sum_pair(p);\n\
         }\n",
    )
    .unwrap();

    let opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };

    // Build 1: pure Cranelift build (all 4 modules compiled with hybrid_c_active = false)
    let res1 = compile_file(&main_f, &opts).expect("initial pure Cranelift build should succeed");
    assert!(!res1.timings.cache_hit);
    assert_eq!(run_binary_exit_code(&out_bin), 31);

    // Build 2: edit `helper.ichor` to call `println_str`, triggering a late per-module C fallback
    // during MIR compilation (not flagged in upfront `cap_summary` intrinsic bits).
    std::fs::write(
        &helper_f,
        "fn helper_val(x: i64) -> i64 {\n\
         \tprintln_str(\"late\");\n\
         \treturn x;\n\
         }\n",
    )
    .unwrap();

    let res2 = compile_file(&main_f, &opts).expect("late C fallback escalation build should succeed");
    assert!(!res2.timings.cache_hit);
    assert_eq!(
        run_binary_exit_code(&out_bin),
        31,
        "binary after late C fallback escalation must exit with 31"
    );

    // Build 3: edit `main.ichor` only while `helper.ichor` remains untouched.
    // Must not silently link a Cranelift `main.o` against a C `helper.o`/`lib.o`.
    std::fs::write(
        &main_f,
        "import lib;\n\
         import util;\n\
         import helper;\n\
         fn main() -> i64 {\n\
         \tlet p = make_pair(add_one(14), helper_val(16));\n\
         \treturn sum_pair(p);\n\
         }\n",
    )
    .unwrap();

    let res3 = compile_file(&main_f, &opts)
        .expect("incremental edit to main.ichor after late C fallback must succeed");
    assert!(!res3.timings.cache_hit);
    assert_eq!(
        run_binary_exit_code(&out_bin),
        31,
        "subsequent incremental edit after late C fallback must still exit with 31"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dev_cache_invalid_link_arg_misses_cache_and_matches_uncached_error() {
    let dir = make_temp_dir("dev_cache_invalid_link_arg");
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_link_arg");
    let main_f = dir.join("main.ichor");

    std::fs::write(&main_f, "fn main() {\n    println_i64(7);\n}\n").unwrap();

    // 1. Warm `--dev --cache`
    let base_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };
    let ok1 = compile_file(&main_f, &base_opts).expect("baseline dev cached build should succeed");
    assert!(!ok1.timings.cache_hit);
    assert_eq!(run_binary_stdout(&out_bin), "7");

    // 2. Add invalid `--link-arg`: MUST NOT hit cache and MUST fail like uncached build.
    let mut bad_cached_opts = base_opts.clone();
    bad_cached_opts
        .link_options
        .extra_args
        .push("--definitely-invalid-linker-flag".to_string());
    let cached_err = compile_file(&main_f, &bad_cached_opts)
        .expect_err("invalid --link-arg with --dev --cache must fail instead of returning cache hit");

    let mut bad_uncached_opts = bad_cached_opts.clone();
    bad_uncached_opts.cache_dir = None;
    let uncached_err = compile_file(&main_f, &bad_uncached_opts)
        .expect_err("invalid --link-arg without cache must fail");

    assert_eq!(
        cached_err.first().map(|d| d.code),
        uncached_err.first().map(|d| d.code),
        "cached and uncached invalid --link-arg builds must fail with matching diagnostic code"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn release_cache_pgo_generate_and_lto_thin_do_not_reuse_lto_none_binary() {
    let dir = make_temp_dir("release_cache_pgo_lto");
    let cache_dir = dir.join(".ichor-cache");
    let pgo_dir = dir.join("pgo-profiles");
    let out_none = dir.join("app_none");
    let out_lto = dir.join("app_lto");
    let out_pgo = dir.join("app_pgo");
    let main_f = dir.join("main.ichor");

    std::fs::write(
        &main_f,
        "fn compute(n: i64) -> i64 {\n\
         \tlet mut s: i64 = 0;\n\
         \tlet mut i: i64 = 0;\n\
         \twhile i < n {\n\
         \t\ts = s + i;\n\
         \t\ti = i + 1;\n\
         \t}\n\
         \treturn s;\n\
         }\n\
         fn main() {\n\
         \tprintln_i64(compute(10));\n\
         }\n",
    )
    .unwrap();

    // 1. Prime `--release --cache` (LtoMode::None, PgoMode::None)
    let base_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 3,
        emit: EmitKind::Binary,
        output_path: Some(out_none.clone()),
        cache_dir: Some(cache_dir.clone()),
        lto: ichor_driver::LtoMode::None,
        pgo: ichor_driver::PgoMode::None,
        ..Default::default()
    };
    let r_none = compile_file(&main_f, &base_opts).expect("release baseline build should succeed");
    assert!(!r_none.timings.cache_hit);
    assert_eq!(run_binary_stdout(&out_none), "45");

    // 2. `--release --cache --lto=thin` must NOT hit the `--lto=none` cache entry
    let mut lto_opts = base_opts.clone();
    lto_opts.output_path = Some(out_lto.clone());
    lto_opts.lto = ichor_driver::LtoMode::Thin;
    let r_lto = compile_file(&main_f, &lto_opts).expect("release --lto=thin build should succeed");
    assert!(
        !r_lto.timings.cache_hit,
        "--lto=thin must miss the --lto=none cache entry"
    );
    assert_eq!(run_binary_stdout(&out_lto), "45");

    // 3. `--release --cache --pgo-generate=<dir>` must NOT hit cache; when host has
    // `libclang_rt.profile`, running the instrumented binary must emit at least one `.profraw`.
    std::fs::create_dir_all(&pgo_dir).unwrap();
    let mut pgo_opts = base_opts.clone();
    pgo_opts.output_path = Some(out_pgo.clone());
    pgo_opts.pgo = ichor_driver::PgoMode::Generate(pgo_dir.clone());
    match compile_file(&main_f, &pgo_opts) {
        Ok(r_pgo) => {
            assert!(
                !r_pgo.timings.cache_hit,
                "--pgo-generate must miss the baseline cache entry"
            );
            assert_eq!(run_binary_stdout(&out_pgo), "45");

            let profraw_count = std::fs::read_dir(&pgo_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("profraw"))
                .count();
            assert!(
                profraw_count >= 1,
                "running --pgo-generate binary must produce at least one .profraw file in {:?}",
                pgo_dir
            );
        }
        Err(diags) => {
            // Host lacks libclang_rt.profile; reaching clang link still proves cache miss.
            assert!(
                diags
                    .iter()
                    .any(|d| d.message.contains("libclang_rt.profile")),
                "unexpected --pgo-generate failure: {:?}",
                diags
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sibling_module_signature_change_invalidates_check_and_dev_build_with_e0225() {
    let dir = make_temp_dir("sibling_sig_invalidation");
    let mod_a = dir.join("a.ichor");
    let mod_b = dir.join("b.ichor");
    let main_f = dir.join("main.ichor");
    let check_cache = dir.join(".ichor-check-cache");
    let build_cache = dir.join(".ichor-build-cache");
    let out_bin = dir.join("app_sibling");

    // Three-module sibling project: main imports a and b; b calls shared_val from a without importing a.
    std::fs::write(&mod_a, "fn shared_val(x: i64) -> i64 {\n    return x + 1;\n}\n").unwrap();
    std::fs::write(
        &mod_b,
        "fn use_shared() -> i64 {\n    return shared_val(41);\n}\n",
    )
    .unwrap();
    std::fs::write(
        &main_f,
        "import a;\nimport b;\nfn main() {\n    println_i64(use_shared());\n}\n",
    )
    .unwrap();

    // 1. Prime check and `--dev --cache` build caches
    let chk1 = check_file_incremental(&main_f, Some(&check_cache), &CheckOptions::default());
    assert!(chk1.diagnostics.is_empty(), "{:?}", chk1.diagnostics);

    let b1 = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), build_cache.clone()))
        .expect("initial sibling build should succeed");
    assert_eq!(run_binary_stdout(&out_bin), "42");
    assert_eq!(b1.timings.modules_recompiled, 3);

    // 2. Body-only edit in a.ichor -> ModuleSignature early cutoff keeps b.ichor green & cached!
    std::fs::write(&mod_a, "fn shared_val(x: i64) -> i64 {\n    return x + 2;\n}\n").unwrap();
    let chk_body = check_file_incremental(&main_f, Some(&check_cache), &CheckOptions::default());
    assert!(chk_body.diagnostics.is_empty(), "{:?}", chk_body.diagnostics);
    let mod_b_id = chk_body.module_ids[&std::fs::canonicalize(&mod_b).unwrap()];
    assert!(
        !chk_body
            .stats
            .reexecuted_typecheck_fns()
            .iter()
            .any(|(mid, _)| *mid == mod_b_id),
        "body-only edit in a.ichor must not re-typecheck sibling b.ichor"
    );

    let b_body = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), build_cache.clone()))
        .expect("body-only sibling rebuild should succeed");
    assert!(!b_body.timings.cache_hit);
    assert_eq!(
        b_body.timings.modules_cached, 2,
        "b.ichor and main.ichor must stay cached on body-only edit in a.ichor"
    );
    assert_eq!(b_body.timings.modules_recompiled, 1);
    assert_eq!(run_binary_stdout(&out_bin), "43");

    // 3. Signature edit in a.ichor: shared_val goes from 1 arg to 2 args -> E0225 in b.ichor!
    std::fs::write(
        &mod_a,
        "fn shared_val(x: i64, y: i64) -> i64 {\n    return x + y;\n}\n",
    )
    .unwrap();

    let chk_sig = check_file_incremental(&main_f, Some(&check_cache), &CheckOptions::default());
    let chk_clean = check_file_incremental(&main_f, None, &CheckOptions::default());
    assert!(
        chk_sig.diagnostics.iter().any(|d| d.code == "E0225"),
        "ichor check --cache must report E0225 on sibling signature mismatch, got {:?}",
        chk_sig.diagnostics
    );
    assert_eq!(
        chk_sig.diagnostics, chk_clean.diagnostics,
        "incremental check diagnostics must match clean check diagnostics"
    );

    let build_err = compile_file(&main_f, &dev_cached_opts(out_bin.clone(), build_cache.clone()))
        .expect_err("ichor build --dev --cache must fail with E0225 on sibling signature mismatch");
    assert!(
        build_err.iter().any(|d| d.code == "E0225"),
        "expected E0225 from incremental dev build, got {:?}",
        build_err
    );

    let _ = std::fs::remove_dir_all(&dir);
}

fn list_spec_cache_filenames(cache_dir: &std::path::Path, native: bool) -> Vec<String> {
    let subdir = if native { "native-objects" } else { "objects" };
    let ext = if native { ".nat" } else { ".o" };
    let mut names: Vec<String> = std::fs::read_dir(cache_dir.join(subdir))
        .expect("spec cache subdir should exist")
        .filter_map(|e| e.ok())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("spec_") && n.ends_with(ext))
        .collect();
    names.sort();
    names
}

fn run_specialization_signature_invalidation_suite(
    name: &str,
    backend: Backend,
    expect_native: bool,
) {
    let dir = make_temp_dir(name);
    let cache_dir = dir.join(".ichor-cache");
    let out_bin = dir.join("app_inc");
    let clean_bin = dir.join("app_clean");

    let types_f = dir.join("types.ichor");
    let gen_f = dir.join("gen.ichor");
    let helper_f = dir.join("helper.ichor");
    let main_f = dir.join("main.ichor");

    // Native ELF64 supports aggregate params/returns up to 8 bytes (e.g. two i32 fields)
    // and falls back when a module defines `const`/`static` items.
    let const_decl = if expect_native {
        ""
    } else {
        "const BONUS: i64 = 10;\n"
    };
    let types_v1 = format!(
        "{const_decl}struct Pair {{ a: i32, b: i32 }}\n\
        enum Tag {{ A, B }}\n\
        struct Box1 {{ first: i32, second: i32 }}\n\
        struct Box2 {{ second: i32, first: i32 }}\n\
        type BoxAlias = Box1;\n\
        fn make_box() -> BoxAlias {{\n\
            return Box1 {{ first: 23, second: 29 }};\n\
        }}\n"
    );

    let gen_v1 = "import types;\n\
        struct Holder<T> { first: T, second: i32 }\n\
        fn eval<T>(p: Pair, tag: Tag, h: Holder<T>, bx: BoxAlias) -> i64 {\n\
            let tag_val: i64 = match tag {\n\
                Tag::A => 100,\n\
                Tag::B => 200,\n\
            };\n\
            return (p.a as i64) + tag_val + (h.second as i64) + (bx.first as i64);\n\
        }\n";

    let helper_v1 = "fn helper_offset() -> i64 {\n    return 1;\n}\n";

    let main_src = "import types;\n\
        import gen;\n\
        import helper;\n\
        fn main() {\n\
            let p = Pair { a: 3, b: 7 };\n\
            let tag = Tag::A;\n\
            let h = Holder::<i32> { first: 11, second: 17 };\n\
            let bx = make_box();\n\
            println_i64(eval::<i32>(p, tag, h, bx) + helper_offset());\n\
        }\n";

    std::fs::write(&types_f, &types_v1).unwrap();
    std::fs::write(&gen_f, gen_v1).unwrap();
    std::fs::write(&helper_f, helper_v1).unwrap();
    std::fs::write(&main_f, main_src).unwrap();

    let inc_opts = CompileOptions {
        backend,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(out_bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };
    let clean_opts = CompileOptions {
        backend,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(clean_bin.clone()),
        cache_dir: None,
        ..Default::default()
    };

    // 1. Cold build populates specialization cache and matches clean uncached build.
    let res1 = compile_file(&main_f, &inc_opts).expect("cold incremental build should succeed");
    if expect_native {
        assert_eq!(res1.backend_used, Some(Backend::Native));
    }
    compile_file(&main_f, &clean_opts).expect("cold clean build should succeed");
    let out1 = run_binary_stdout(&out_bin);
    assert_eq!(out1, run_binary_stdout(&clean_bin));
    assert_eq!(out1, "144"); // 3 + 100 + 17 + 23 + 1

    let spec_files_after_cold = list_spec_cache_filenames(&cache_dir, expect_native);
    assert!(
        !spec_files_after_cold.is_empty(),
        "expected cached specialization artifacts after cold build"
    );

    // 2. Non-generic function body edit in helper.ichor must reuse cached specialization artifacts.
    std::fs::write(&helper_f, "fn helper_offset() -> i64 {\n    return 5;\n}\n").unwrap();
    let res_body =
        compile_file(&main_f, &inc_opts).expect("warm non-generic body edit should succeed");
    if expect_native {
        assert_eq!(res_body.backend_used, Some(Backend::Native));
    }
    assert_eq!(res_body.timings.modules_recompiled, 1);
    assert_eq!(res_body.timings.modules_cached, 3);
    assert_eq!(
        list_spec_cache_filenames(&cache_dir, expect_native),
        spec_files_after_cold,
        "non-generic function body edit must reuse cached specialization artifacts without creating new spec keys"
    );
    compile_file(&main_f, &clean_opts).expect("clean build after body edit should succeed");
    let out_body = run_binary_stdout(&out_bin);
    assert_eq!(out_body, run_binary_stdout(&clean_bin));
    assert_eq!(out_body, "148");

    let mut prev_spec_count = spec_files_after_cold.len();

    // 3. Reorder non-generic `struct Pair` fields (a, b -> b, a).
    let types_pair =
        types_v1.replace("struct Pair { a: i32, b: i32 }", "struct Pair { b: i32, a: i32 }");
    std::fs::write(&types_f, &types_pair).unwrap();
    let res_pair =
        compile_file(&main_f, &inc_opts).expect("rebuild after Pair reorder should succeed");
    if expect_native {
        assert_eq!(res_pair.backend_used, Some(Backend::Native));
    }
    let after_pair = list_spec_cache_filenames(&cache_dir, expect_native);
    assert!(
        after_pair.len() > prev_spec_count,
        "non-generic struct field reorder must generate a new specialization cache key"
    );
    prev_spec_count = after_pair.len();
    compile_file(&main_f, &clean_opts).expect("clean build after Pair reorder should succeed");
    assert_eq!(
        run_binary_stdout(&out_bin),
        run_binary_stdout(&clean_bin),
        "incremental output must match clean build after non-generic struct field reordering"
    );
    assert_eq!(run_binary_stdout(&out_bin), "148");

    // 4. Reorder `enum Tag` variants (A, B -> B, A).
    let types_enum = types_pair.replace("enum Tag { A, B }", "enum Tag { B, A }");
    std::fs::write(&types_f, &types_enum).unwrap();
    let res_enum =
        compile_file(&main_f, &inc_opts).expect("rebuild after Tag reorder should succeed");
    if expect_native {
        assert_eq!(res_enum.backend_used, Some(Backend::Native));
    }
    let after_enum = list_spec_cache_filenames(&cache_dir, expect_native);
    assert!(
        after_enum.len() > prev_spec_count,
        "enum variant reorder must generate a new specialization cache key"
    );
    prev_spec_count = after_enum.len();
    compile_file(&main_f, &clean_opts).expect("clean build after Tag reorder should succeed");
    assert_eq!(
        run_binary_stdout(&out_bin),
        run_binary_stdout(&clean_bin),
        "incremental output must match clean build after enum variant reordering"
    );
    assert_eq!(run_binary_stdout(&out_bin), "148");

    // 5. Reorder generic `struct Holder<T>` fields (first, second -> second, first).
    let gen_holder = gen_v1.replace(
        "struct Holder<T> { first: T, second: i32 }",
        "struct Holder<T> { second: i32, first: T }",
    );
    std::fs::write(&gen_f, &gen_holder).unwrap();
    let res_holder =
        compile_file(&main_f, &inc_opts).expect("rebuild after Holder<T> reorder should succeed");
    if expect_native {
        assert_eq!(res_holder.backend_used, Some(Backend::Native));
    }
    let after_holder = list_spec_cache_filenames(&cache_dir, expect_native);
    assert!(
        after_holder.len() > prev_spec_count,
        "generic struct field reorder must generate a new specialization cache key"
    );
    prev_spec_count = after_holder.len();
    compile_file(&main_f, &clean_opts).expect("clean build after Holder<T> reorder should succeed");
    assert_eq!(
        run_binary_stdout(&out_bin),
        run_binary_stdout(&clean_bin),
        "incremental output must match clean build after generic struct field reordering"
    );
    assert_eq!(run_binary_stdout(&out_bin), "148");

    // 6. Edit `type BoxAlias` target (Box1 -> Box2, which swaps field layout).
    let types_alias = types_enum
        .replace("type BoxAlias = Box1;", "type BoxAlias = Box2;")
        .replace(
            "return Box1 { first: 23, second: 29 };",
            "return Box2 { second: 29, first: 23 };",
        );
    std::fs::write(&types_f, &types_alias).unwrap();
    let res_alias =
        compile_file(&main_f, &inc_opts).expect("rebuild after type alias edit should succeed");
    if expect_native {
        assert_eq!(res_alias.backend_used, Some(Backend::Native));
    }
    let after_alias = list_spec_cache_filenames(&cache_dir, expect_native);
    assert!(
        after_alias.len() > prev_spec_count,
        "type alias target edit must generate a new specialization cache key"
    );
    prev_spec_count = after_alias.len();
    compile_file(&main_f, &clean_opts).expect("clean build after type alias edit should succeed");
    assert_eq!(
        run_binary_stdout(&out_bin),
        run_binary_stdout(&clean_bin),
        "incremental output must match clean build after type alias target edit"
    );
    assert_eq!(run_binary_stdout(&out_bin), "148");

    // 7. Edit `const BONUS` initializer (10 -> 50).
    let types_const = if expect_native {
        format!("const BONUS: i64 = 50;\n{}", types_alias)
    } else {
        types_alias.replace("const BONUS: i64 = 10;", "const BONUS: i64 = 50;")
    };
    std::fs::write(&types_f, &types_const).unwrap();
    compile_file(&main_f, &inc_opts).expect("rebuild after const edit should succeed");
    if !expect_native {
        let after_const = list_spec_cache_filenames(&cache_dir, false);
        assert!(
            after_const.len() > prev_spec_count,
            "const initializer edit must generate a new specialization cache key"
        );
    }
    compile_file(&main_f, &clean_opts).expect("clean build after const edit should succeed");
    assert_eq!(
        run_binary_stdout(&out_bin),
        run_binary_stdout(&clean_bin),
        "incremental output must match clean build after const initializer edit"
    );
    assert_eq!(run_binary_stdout(&out_bin), "148");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn specialization_cache_invalidates_on_type_const_alias_edits_cranelift() {
    run_specialization_signature_invalidation_suite(
        "spec_sig_invalidation_cranelift",
        Backend::Cranelift,
        false,
    );
}

#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn specialization_cache_invalidates_on_type_const_alias_edits_native() {
    run_specialization_signature_invalidation_suite(
        "spec_sig_invalidation_native",
        Backend::Auto,
        true,
    );
}
