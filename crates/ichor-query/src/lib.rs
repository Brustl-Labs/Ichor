pub mod cache;
pub mod engine;
pub mod fingerprint;
pub mod pipeline;

pub use cache::{
    apply_query_delta, decode_disk_cache, decode_module_shard, decode_module_shard_cap_summary,
    decode_module_shard_memos, decode_module_shard_signature_only, decode_query_delta,
    decode_query_index, load_disk_cache, load_module_shard, load_module_shard_cap_summary,
    load_module_shard_memos, load_module_shard_signature_only, load_query_delta, load_query_index,
    module_shard_path, save_disk_cache, save_module_shard, save_query_delta, save_query_index,
    CacheLoadError, CachedCapabilitySummary, CachedConstSig, CachedFileMeta, CachedFnSig,
    CachedImplSig, CachedModuleSignature, CachedStaticSig, CachedTraitMethodSig, CachedTraitSig,
    DiskCacheData, ModuleShardData, ModuleShardSummary, QueryDeltaData, QueryIndexData,
    CACHE_DELTA_FILENAME, CACHE_DELTA_MAGIC, CACHE_FILENAME, CACHE_FORMAT_VERSION,
    CACHE_INDEX_FILENAME, CACHE_MAGIC, CACHE_MODULES_DIR, CAP_FLAG_ECO_INTRINSICS,
    CAP_FLAG_MEM_INTRINSICS, CAP_FLAG_RT_BRIDGE, CAP_FLAG_SYNC_INTRINSICS,
    CAP_FLAG_SYS_INTRINSICS, DELTA_COMPACT_MAX_REVISIONS, DELTA_COMPACT_MODULE_RATIO_DEN,
    DELTA_COMPACT_MODULE_RATIO_NUM, LEGACY_CACHE_FILENAME, MODULE_SHARD_MAGIC,
};
pub use engine::{MemoMeta, ModuleId, QueryCycleError, QueryKey, QueryRuntime, QueryStats, Revision};
pub use fingerprint::{
    fingerprint_bytes, fingerprint_diagnostics, fingerprint_fn_body, fingerprint_static_init,
    fingerprint_str, Fingerprint, Hasher128,
};
pub use pipeline::{
    check_project_incremental, default_resolve_import, FrontendCheckOptions, FrontendCheckOutput,
    FrontendTimings, ImportResolver, IncrementalFrontend, LoweredModuleCodegen,
    ModuleGraphDiscovery, ResolvedSymbols, SOURCE_EXTENSION,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_test_dir(prefix: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ichor_query_test_{}_{}_{}",
            prefix,
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn red_green_early_cutoff_on_single_fn_body_edit() {
        let dir = temp_test_dir("early_cutoff");
        let mod_a = dir.join("mod_a.ichor");
        let mod_b = dir.join("mod_b.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(
            &mod_a,
            "fn helper_one(x: i64) -> i64 {\n    return x + 1;\n}\n\
             fn helper_two(x: i64) -> i64 {\n    return x * 2;\n}\n",
        )
        .unwrap();
        std::fs::write(
            &mod_b,
            "fn b_fn(x: i64) -> i64 {\n    return x + 10;\n}\n",
        )
        .unwrap();
        std::fs::write(
            &main_f,
            "import mod_a;\nimport mod_b;\nfn main() {\n    let a = helper_one(5);\n    let b = helper_two(a);\n    let c = b_fn(b);\n    println_i64(c);\n}\n",
        )
        .unwrap();

        let cache_dir = dir.join(".ichor-cache");
        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };

        // Run 1: clean build
        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        assert!(!out1.stats.disk_cache_loaded);
        assert_eq!(out1.stats.reexecuted_typecheck_fns().len(), 4);

        // Run 2: edit ONLY helper_one's body (with extra lines shifting helper_two's byte offsets!)
        std::fs::write(
            &mod_a,
            "fn helper_one(x: i64) -> i64 {\n    let tmp = x + 42;\n    return tmp + 1;\n}\n\
             fn helper_two(x: i64) -> i64 {\n    return x * 2;\n}\n",
        )
        .unwrap();

        let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        assert!(out2.stats.disk_cache_loaded);
        assert!(!out2.stats.disk_cache_fallback);

        // ONLY helper_one should have been typechecked!
        let rechecked = out2.stats.reexecuted_typecheck_fns();
        assert_eq!(rechecked.len(), 1, "expected only 1 fn rechecked, got {:?}", rechecked);
        assert_eq!(rechecked[0].1, "helper_one");

        // ONLY mod_a should have been re-parsed!
        let reparsed = out2.stats.reexecuted_parses();
        assert_eq!(reparsed.len(), 1, "expected only mod_a reparsed, got {:?}", reparsed);
        let mod_a_canon = std::fs::canonicalize(&mod_a).unwrap();
        assert_eq!(reparsed[0], out2.module_ids[&mod_a_canon]);

        // Early cutoff should have occurred (ModuleSignature, ModuleImports, FnBodyAst(helper_two))
        assert!(out2.stats.early_cutoffs >= 2);
        assert!(out2.stats.green_hits >= 3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signature_edit_invalidates_dependent_caller_module() {
        let dir = temp_test_dir("sig_invalidation");
        let leaf = dir.join("leaf.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(&leaf, "fn compute(x: i64) -> i64 {\n    return x + 1;\n}\n").unwrap();
        std::fs::write(
            &main_f,
            "import leaf;\nfn main() {\n    let v: i64 = compute(5);\n    println_i64(v);\n}\n",
        )
        .unwrap();

        let cache_dir = dir.join(".ichor-cache");
        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir),
            ..Default::default()
        };

        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty());

        // Change signature of `compute` to return `bool` -> caller `main` must be re-checked and fail!
        std::fs::write(&leaf, "fn compute(x: i64) -> bool {\n    return x > 0;\n}\n").unwrap();

        let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(
            !out2.diagnostics.is_empty(),
            "expected type mismatch diagnostic in caller `main` after signature change"
        );
        assert!(out2.diagnostics.iter().any(|d| d.code == "E0205"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupted_and_stale_disk_cache_falls_back_safely() {
        let dir = temp_test_dir("corrupt_cache");
        let main_f = dir.join("main.ichor");
        std::fs::write(&main_f, "fn main() {\n    let x = 1 + 2;\n    println_i64(x);\n}\n")
            .unwrap();

        let cache_dir = dir.join(".ichor-cache");
        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            compiler_version: "0.1.0".to_string(),
            ..Default::default()
        };

        // Prime cache
        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty());
        let cache_file = cache_dir.join(CACHE_FILENAME);
        assert!(cache_file.is_file());

        // 1. Corrupt bytes in cache file -> must safely fall back to clean compile
        std::fs::write(&cache_file, b"CORRUPTED_GARBAGE_BYTES_1234567890").unwrap();
        let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out2.diagnostics.is_empty());
        assert!(out2.stats.disk_cache_fallback);
        assert!(!out2.stats.disk_cache_loaded);

        // 2. Stale compiler version -> must safely fall back to clean compile
        let opts_v2 = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            compiler_version: "0.2.0-next".to_string(),
            ..Default::default()
        };
        let out3 = check_project_incremental(&main_f, &default_resolve_import, &opts_v2);
        assert!(out3.diagnostics.is_empty());
        assert!(out3.stats.disk_cache_fallback);
        assert!(!out3.stats.disk_cache_loaded);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_circular_module_and_type_dependencies_deterministically() {
        let dir = temp_test_dir("cycles");

        // Circular module imports: a -> b -> a
        let a = dir.join("a.ichor");
        let b = dir.join("b.ichor");
        std::fs::write(&a, "import b;\nfn fa() {}\n").unwrap();
        std::fs::write(&b, "import a;\nfn fb() {}\n").unwrap();

        let opts = FrontendCheckOptions::default();
        let out_mod = check_project_incremental(&a, &default_resolve_import, &opts);
        assert!(
            out_mod.diagnostics.iter().any(|d| d.code == "E0122"),
            "expected E0122 circular module import, got {:?}",
            out_mod.diagnostics
        );

        // Circular by-value struct types: Alpha -> Beta -> Alpha
        let ty_file = dir.join("type_cycle.ichor");
        std::fs::write(
            &ty_file,
            "struct Alpha { b: Beta }\nstruct Beta { a: Alpha }\nfn main() {}\n",
        )
        .unwrap();
        let out_ty = check_project_incremental(&ty_file, &default_resolve_import, &opts);
        assert!(
            out_ty.diagnostics.iter().any(|d| d.code == "E0243"),
            "expected E0243 circular type dependency, got {:?}",
            out_ty.diagnostics
        );

        // Box<T> breaks the cycle and must NOT trigger E0243
        let ok_file = dir.join("boxed_recursive.ichor");
        std::fs::write(
            &ok_file,
            "struct Node { val: i64, next: Box<Node> }\nfn main() {}\n",
        )
        .unwrap();
        let out_ok = check_project_incremental(&ok_file, &default_resolve_import, &opts);
        assert!(
            !out_ok.diagnostics.iter().any(|d| d.code == "E0243"),
            "Box<Node> should not be flagged as infinite-size cycle: {:?}",
            out_ok.diagnostics
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn in_memory_source_overlay_overrides_disk_and_falls_back_on_removal() {
        let dir = temp_test_dir("overlay");
        let helper = dir.join("helper.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(&helper, "fn get_val() -> i64 {\n    return 42;\n}\n").unwrap();
        std::fs::write(
            &main_f,
            "import helper;\nfn main() {\n    let x: i64 = get_val();\n    println_i64(x);\n}\n",
        )
        .unwrap();

        let frontend = IncrementalFrontend::new("0.1.0");
        let opts = FrontendCheckOptions::default();

        // Disk state compiles cleanly
        let out1 = frontend.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);

        // Unsaved in-memory overlay changes helper return type to bool -> main must fail with E0205
        frontend.set_source_overlay(
            &helper,
            "fn get_val() -> bool {\n    return true;\n}\n".to_string(),
        );
        frontend.next_revision();
        let out2 = frontend.check_project(&main_f, &default_resolve_import, &opts);
        assert!(
            out2.diagnostics.iter().any(|d| d.code == "E0205"),
            "expected E0205 from unsaved overlay, got {:?}",
            out2.diagnostics
        );

        // Removing overlay falls back to disk -> compiles cleanly again
        frontend.remove_source_overlay(&helper);
        frontend.next_revision();
        let out3 = frontend.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out3.diagnostics.is_empty(), "{:?}", out3.diagnostics);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn full_program_check_single_file(path: &std::path::Path) -> Vec<ichor_span::Diagnostic> {
        let canon = std::fs::canonicalize(path)
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .to_string();
        let src = std::fs::read_to_string(path).unwrap();
        let tokens = match ichor_lexer::lex(&src) {
            Ok(t) => t,
            Err(l_diags) => {
                return l_diags
                    .into_iter()
                    .map(|d| d.with_file(canon.clone()))
                    .collect();
            }
        };
        let program = match ichor_parser::parse(&tokens) {
            Ok(p) => p,
            Err(p_diags) => {
                return p_diags
                    .into_iter()
                    .map(|d| d.with_file(canon.clone()))
                    .collect();
            }
        };
        let (typed, mut diags) = ichor_typeck::check_program_lossy(&program);
        if let Err(b_diags) = ichor_borrowck::check_borrows(&program, &typed) {
            diags.extend(b_diags);
        }
        diags
            .into_iter()
            .map(|d| d.with_file(canon.clone()))
            .collect()
    }

    #[test]
    fn binary_cache_roundtrip_and_v1_format_mismatch() {
        let dir = temp_test_dir("cache_v2_codec");
        let main_f = dir.join("main.ichor");
        let cache_dir = dir.join(".ichor-cache");

        // Exercise every normative signature item kind in the v2 binary codec
        std::fs::write(
            &main_f,
            "enum Color { Red, Rgb(u8, u8, u8) }\n\
             type Word = i64;\n\
             const LIMIT: i64 = 42;\n\
             static mut COUNTER: i64 = 0;\n\
             effect Io { fn log(x: i64); }\n\
             trait Show { fn show(self) -> i64; }\n\
             struct Point { x: i64, y: i64 }\n\
             impl Show for Point {\n\
                 fn show(self) -> i64 { return self.x + self.y; }\n\
             }\n\
             fn helper(move p: Point, cb: fn(i64) -> bool) -> i64 needs Io {\n\
                 let _b = cb(p.x);\n\
                 return p.y + LIMIT;\n\
             }\n\
             fn main() {}\n",
        )
        .unwrap();

        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            compiler_version: "0.1.0".to_string(),
            ..Default::default()
        };

        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);

        // Load back from disk and verify every normative field round-tripped faithfully
        let cache_file = cache_dir.join(CACHE_FILENAME);
        let loaded = load_disk_cache(&cache_file, "0.1.0").unwrap();
        let loaded_sig = loaded.module_signatures.get(&out1.entry_id).unwrap();
        assert!(loaded_sig.uses_normative);
        assert!(!loaded_sig.needs_lowering);
        assert_eq!(loaded_sig.enums.len(), 1);
        assert_eq!(loaded_sig.enums[0].name, "Color");
        assert_eq!(loaded_sig.type_aliases.len(), 1);
        assert_eq!(loaded_sig.type_aliases[0].name, "Word");
        assert_eq!(loaded_sig.consts.len(), 1);
        assert_eq!(loaded_sig.consts[0].name, "LIMIT");
        assert_eq!(loaded_sig.statics.len(), 1);
        assert_eq!(loaded_sig.statics[0].name, "COUNTER");
        assert_eq!(loaded_sig.effects.len(), 1);
        assert_eq!(loaded_sig.effects[0].name, "Io");
        assert_eq!(loaded_sig.traits.len(), 1);
        assert_eq!(loaded_sig.traits[0].name, "Show");
        assert_eq!(loaded_sig.impls.len(), 1);
        assert_eq!(loaded_sig.fn_sigs.len(), 2);
        let helper_sig = loaded_sig.fn_sigs.iter().find(|f| f.name == "helper").unwrap();
        assert_eq!(helper_sig.params[0].mode, ichor_ast::ParamMode::Move);
        assert_eq!(helper_sig.needs, vec![vec!["Io".to_string()]]);

        // Verify v1 format version triggers CacheLoadError::FormatVersionMismatch cleanly
        let mut raw = std::fs::read(&cache_file).unwrap();
        raw[8..12].copy_from_slice(&1u32.to_le_bytes());
        let body_len = raw.len() - 8;
        let mut checksum: u64 = 0xcbf29ce484222325;
        for &b in &raw[..body_len] {
            checksum ^= b as u64;
            checksum = checksum.wrapping_mul(0x100000001b3);
        }
        raw[body_len..body_len + 8].copy_from_slice(&checksum.to_le_bytes());
        std::fs::write(&cache_file, &raw).unwrap();

        let err = load_disk_cache(&cache_file, "0.1.0").unwrap_err();
        assert_eq!(
            err,
            CacheLoadError::FormatVersionMismatch {
                expected: CACHE_FORMAT_VERSION,
                found: 1,
            }
        );

        // And check_project_incremental falls back cleanly without panicking
        let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        assert!(out2.stats.disk_cache_fallback);
        assert!(!out2.stats.disk_cache_loaded);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zero_change_warm_check_40_modules_parses_zero_files() {
        let dir = temp_test_dir("warm_40m_zero_parse");
        let num_modules = 40usize;
        let mut imports = Vec::new();
        let mut calls = Vec::new();

        for m in 0..num_modules {
            let mod_path = dir.join(format!("mod_{m}.ichor"));
            let mut body = String::new();
            if m == 0 {
                body.push_str("enum Mode { Fast, Slow }\nconst BASE: i64 = 10;\ntype Num = i64;\n");
            }
            for f in 0..5 {
                body.push_str(&format!(
                    "fn m{m}_f{f}(x: i64) -> i64 {{\n    let mut s = x + {f};\n    for i in 0..3 {{\n        s += i;\n    }}\n    return s;\n}}\n"
                ));
            }
            std::fs::write(&mod_path, body).unwrap();
            imports.push(format!("import mod_{m};"));
            calls.push(format!("    total += m{m}_f0(1);"));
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
            ..Default::default()
        };

        // Run 1: cold build primes disk cache
        let out1 = check_project_incremental(&main_path, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        assert!(!out1.stats.disk_cache_loaded);
        assert_eq!(out1.module_files.len(), 41);

        // Run 2: zero-change warm build via IncrementalFrontend
        let frontend = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);

        let out2 = frontend.check_project(&main_path, &default_resolve_import, &opts);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        assert!(out2.stats.disk_cache_loaded);
        assert!(!out2.stats.disk_cache_fallback);
        assert_eq!(
            frontend.ensure_parsed_ast_calls(),
            0,
            "zero-change warm check must not call ensure_parsed_ast"
        );
        assert_eq!(out2.timings.lex_us, 0, "expected lex_us == 0 on warm check");
        assert_eq!(
            out2.timings.parse_us, 0,
            "expected parse_us == 0 on warm check"
        );
        assert!(
            out2.stats.reexecuted_parses().is_empty(),
            "expected zero re-executed parses"
        );
        assert!(
            out2.stats.reexecuted_typecheck_fns().is_empty(),
            "expected zero re-executed typecheck_fns"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unused_enum_single_fn_body_edit_keeps_name_resolution_green() {
        let dir = temp_test_dir("unused_enum_early_cutoff");
        let mod_0 = dir.join("mod_0.ichor");
        let mod_1 = dir.join("mod_1.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(
            &mod_0,
            "enum DummyTag { A, B }\n\
             fn mod_0_fn_0(x: i64) -> i64 {\n    return x + 1;\n}\n\
             fn mod_0_fn_1(x: i64) -> i64 {\n    return x + 2;\n}\n",
        )
        .unwrap();
        std::fs::write(
            &mod_1,
            "fn mod_1_fn_0(x: i64) -> i64 {\n    return x * 3;\n}\n",
        )
        .unwrap();
        std::fs::write(
            &main_f,
            "import mod_0;\nimport mod_1;\nfn main() {\n    let v = mod_0_fn_0(1) + mod_0_fn_1(2) + mod_1_fn_0(3);\n    println_i64(v);\n}\n",
        )
        .unwrap();

        let cache_dir = dir.join(".ichor-cache");
        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };

        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        assert_eq!(out1.stats.reexecuted_typecheck_fns().len(), 4);

        // Edit only mod_0_fn_0's body (adding lines to shift mod_0_fn_1's byte spans)
        std::fs::write(
            &mod_0,
            "enum DummyTag { A, B }\n\
             fn mod_0_fn_0(x: i64) -> i64 {\n    let tmp = x + 99;\n    return tmp + 1;\n}\n\
             fn mod_0_fn_1(x: i64) -> i64 {\n    return x + 2;\n}\n",
        )
        .unwrap();

        let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        assert!(out2.stats.disk_cache_loaded);

        let rechecked = out2.stats.reexecuted_typecheck_fns();
        assert_eq!(
            rechecked.len(),
            1,
            "expected only mod_0_fn_0 re-checked, got {:?}",
            rechecked
        );
        assert_eq!(rechecked[0].1, "mod_0_fn_0");

        for key in &out2.stats.reexecuted_queries {
            assert!(
                !matches!(key, QueryKey::NameResolution(_)),
                "NameResolution should stay green via early cutoff, but re-executed {:?}",
                key
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn normative_constructs_run_through_red_green_typecheck_fn_body() {
        let dir = temp_test_dir("normative_red_green");
        let helper = dir.join("helper.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(
            &helper,
            "enum Status { Ok, Err }\n\
             const OFFSET: i64 = 7;\n\
             type Score = i64;\n\
             fn score_status(s: Status) -> Score {\n\
                 let mut acc: Score = OFFSET;\n\
                 match s {\n\
                     Status::Ok => { acc += 1; }\n\
                     Status::Err => { acc += 2; }\n\
                 }\n\
                 for i in 0..3 {\n\
                     acc += i;\n\
                 }\n\
                 let mut k = 0;\n\
                 loop {\n\
                     if k >= 2 { break; }\n\
                     k += 1;\n\
                 }\n\
                 return acc + k;\n\
             }\n\
             fn untouched(x: Score) -> Score {\n\
                 let label = \"hello\";\n\
                 let _n = label.len();\n\
                 return x + OFFSET;\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            &main_f,
            "import helper;\nfn main() {\n    let a = score_status(Status::Ok);\n    let b = untouched(a);\n    println_i64(b);\n}\n",
        )
        .unwrap();

        let cache_dir = dir.join(".ichor-cache");
        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };

        // Clean run must go through red-green TypecheckFnBody for all 3 functions
        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        assert_eq!(out1.stats.reexecuted_typecheck_fns().len(), 3);

        // Edit body of score_status only
        let edited = std::fs::read_to_string(&helper)
            .unwrap()
            .replace("acc += 1;", "acc += 10;");
        std::fs::write(&helper, edited).unwrap();

        let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        let rechecked = out2.stats.reexecuted_typecheck_fns();
        assert_eq!(rechecked.len(), 1, "expected only score_status rechecked: {:?}", rechecked);
        assert_eq!(rechecked[0].1, "score_status");
        assert!(
            !out2
                .stats
                .reexecuted_queries
                .iter()
                .any(|k| matches!(k, QueryKey::NameResolution(_))),
            "NameResolution must stay green"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn whole_program_fallback_parses_each_file_at_most_once() {
        let dir = temp_test_dir("fallback_single_parse");
        let traits_f = dir.join("traits.ichor");
        let impls_f = dir.join("impls.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(
            &traits_f,
            "trait Measurable {\n    fn measure(self) -> i64;\n}\n",
        )
        .unwrap();
        std::fs::write(
            &impls_f,
            "import traits;\n\
             struct Boxed { val: i64 }\n\
             impl Measurable for Boxed {\n\
                 fn measure(self) -> i64 {\n\
                     return self.val;\n\
                 }\n\
             }\n",
        )
        .unwrap();
        std::fs::write(
            &main_f,
            "import impls;\nfn main() {\n    let b = Boxed { val: 42 };\n    println_i64(b.measure());\n}\n",
        )
        .unwrap();

        let frontend = IncrementalFrontend::new("test");
        let opts = FrontendCheckOptions::default();
        let out = frontend.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out.diagnostics.is_empty(), "{:?}", out.diagnostics);
        assert_eq!(out.module_files.len(), 3);
        // Each file must be parsed at most once during fallback (never re-read/re-parsed twice).
        assert!(
            frontend.ensure_parsed_ast_calls() <= 3,
            "expected <= 3 ensure_parsed_ast calls, got {}",
            frontend.ensure_parsed_ast_calls()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parity_incremental_vs_full_program_normative_and_non_normative() {
        let dir = temp_test_dir("parity_fixtures");
        let fixtures: Vec<(&str, &str)> = vec![
            (
                "non_normative_ok.ichor",
                "struct Pair { a: i64, b: i64 }\nfn sum(p: Pair) -> i64 { return p.a + p.b; }\nfn main() { let p = Pair { a: 1, b: 2 }; println_i64(sum(p)); }\n",
            ),
            (
                "non_normative_err.ichor",
                "fn bad(x: i64) -> bool { return x + 1; }\nfn main() {}\n",
            ),
            (
                "enum_match_ok.ichor",
                "enum Dir { Up, Down }\nfn to_num(d: Dir) -> i64 {\n    match d {\n        Dir::Up => { return 1; }\n        Dir::Down => { return 2; }\n    }\n}\nfn main() { println_i64(to_num(Dir::Up)); }\n",
            ),
            (
                "enum_match_non_exhaustive.ichor",
                "enum Dir { Up, Down }\nfn to_num(d: Dir) -> i64 {\n    match d {\n        Dir::Up => { return 1; }\n    }\n    return 0;\n}\nfn main() {}\n",
            ),
            (
                "const_mismatch.ichor",
                "const BAD: bool = 123;\nfn main() {}\n",
            ),
            (
                "type_alias_mismatch.ichor",
                "type Count = i64;\nfn f() -> Count { return true; }\nfn main() {}\n",
            ),
            (
                "effect_unhandled.ichor",
                "effect Net { fn ping() -> i64; }\nfn callee() -> i64 needs Net { return 1; }\nfn main() { let _x = callee(); }\n",
            ),
            (
                "move_param_borrowck.ichor",
                "struct Res { id: i64 }\nfn consume(move r: Res) -> i64 { return r.id; }\nfn main() {\n    let r = Res { id: 1 };\n    let _a = consume(r);\n    let _b = consume(r);\n}\n",
            ),
            (
                "trait_missing_method.ichor",
                "trait Greet { fn hi(self) -> i64; }\nstruct S { x: i64 }\nimpl Greet for S {}\nfn main() {}\n",
            ),
        ];

        let opts = FrontendCheckOptions::default();
        for (name, src) in fixtures {
            let path = dir.join(name);
            std::fs::write(&path, src).unwrap();
            let full = full_program_check_single_file(&path);
            let inc = check_project_incremental(&path, &default_resolve_import, &opts);
            assert_eq!(
                inc.diagnostics, full,
                "diagnostic mismatch for fixture `{name}`:\nincremental={:?}\nfull={:?}",
                inc.diagnostics, full
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compiler_and_std_normative_modules_use_red_green_path() {
        let workspace_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .to_path_buf();

        // Pick real compiler/ and std/ modules that use normative syntax (const/enum/type/for/loop/match/strings)
        // without requiring whole-program lowering (e.g., no generic instantiations like Result<T, E>).
        let candidates = [
            workspace_root.join("compiler/buf.ichor"),
            workspace_root.join("compiler/lexer.ichor"),
            workspace_root.join("std/test.ichor"),
        ];

        let opts = FrontendCheckOptions::default();
        for path in candidates {
            if !path.is_file() {
                continue;
            }
            let inc = check_project_incremental(&path, &default_resolve_import, &opts);
            assert!(
                !inc.stats.reexecuted_typecheck_fns().is_empty(),
                "expected {:?} to run through red-green TypecheckFnBody path, not whole-program fallback",
                path
            );
        }
    }

    #[test]
    fn incremental_cache_detects_let_pat_for_match_and_closure_edits() {
        let cases: &[(&str, &str, &str)] = &[
            (
                "let_pat_binding",
                "fn f() -> i64 {\n    let (a, b) = (1, 2);\n    return a + b;\n}\nfn main() { println_i64(f()); }\n",
                "fn f() -> i64 {\n    let (x, b) = (1, 2);\n    return a + b;\n}\nfn main() { println_i64(f()); }\n",
            ),
            (
                "let_pat_type_annot",
                "fn f() -> i64 {\n    let (a, b): (i64, i64) = (1, 2);\n    return a + b;\n}\nfn main() { println_i64(f()); }\n",
                "fn f() -> i64 {\n    let (a, b): (bool, i64) = (1, 2);\n    return a + b;\n}\nfn main() { println_i64(f()); }\n",
            ),
            (
                "for_loop_pat",
                "fn f() -> i64 {\n    let mut acc = 0;\n    for i in 0..3 {\n        acc += i;\n    }\n    return acc;\n}\nfn main() { println_i64(f()); }\n",
                "fn f() -> i64 {\n    let mut acc = 0;\n    for j in 0..3 {\n        acc += i;\n    }\n    return acc;\n}\nfn main() { println_i64(f()); }\n",
            ),
            (
                "match_arm_pat",
                "fn f(v: i64) -> i64 {\n    match v {\n        x => { return x; }\n    }\n}\nfn main() { println_i64(f(1)); }\n",
                "fn f(v: i64) -> i64 {\n    match v {\n        y => { return x; }\n    }\n}\nfn main() { println_i64(f(1)); }\n",
            ),
            (
                "closure_param_name",
                "fn f() -> i64 {\n    let add1 = |x: i64| x + 1;\n    return add1(5);\n}\nfn main() { println_i64(f()); }\n",
                "fn f() -> i64 {\n    let add1 = |y: i64| x + 1;\n    return add1(5);\n}\nfn main() { println_i64(f()); }\n",
            ),
            (
                "closure_param_type",
                "fn f() -> i64 {\n    let add1 = |x: i64| x + 1;\n    return add1(5);\n}\nfn main() { println_i64(f()); }\n",
                "fn f() -> i64 {\n    let add1 = |x: bool| x + 1;\n    return add1(5);\n}\nfn main() { println_i64(f()); }\n",
            ),
        ];

        for &(name, good_src, bad_src) in cases {
            let dir = temp_test_dir(&format!("incr_fp_{name}"));
            let main_f = dir.join("main.ichor");
            let cache_dir = dir.join(".ichor-cache");
            let opts = FrontendCheckOptions {
                cache_dir: Some(cache_dir),
                ..Default::default()
            };

            std::fs::write(&main_f, good_src).unwrap();
            let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(
                out1.diagnostics.is_empty(),
                "case `{name}` baseline should pass, got {:?}",
                out1.diagnostics
            );

            std::fs::write(&main_f, bad_src).unwrap();
            let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(
                out2.stats.disk_cache_loaded,
                "case `{name}` should load disk cache"
            );
            assert!(
                !out2.diagnostics.is_empty(),
                "case `{name}` must report diagnostics after broken edit (no false green)"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn incremental_cache_detects_path_call_try_catch_and_provide_edits() {
        // 1. TryCatch catch_pat edit
        {
            let dir = temp_test_dir("incr_fp_try_catch");
            let main_f = dir.join("main.ichor");
            let cache_dir = dir.join(".ichor-cache");
            let opts = FrontendCheckOptions {
                cache_dir: Some(cache_dir),
                ..Default::default()
            };

            let good = "fn might_fail(x: i64) -> i64 fails i64 {\n    return x;\n}\n\
                        fn f() -> i64 {\n\
                            return try {\n\
                                might_fail(1)?\n\
                            } catch (err) {\n\
                                err\n\
                            };\n\
                        }\n\
                        fn main() { println_i64(f()); }\n";
            let bad = "fn might_fail(x: i64) -> i64 fails i64 {\n    return x;\n}\n\
                       fn f() -> i64 {\n\
                           return try {\n\
                               might_fail(1)?\n\
                           } catch (other) {\n\
                               err\n\
                           };\n\
                       }\n\
                       fn main() { println_i64(f()); }\n";

            std::fs::write(&main_f, good).unwrap();
            let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);

            std::fs::write(&main_f, bad).unwrap();
            let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(out2.stats.disk_cache_loaded);
            assert!(
                !out2.diagnostics.is_empty(),
                "TryCatch catch_pat rename must invalidate cache and report diagnostics"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }

        // 2. Provide key path edit
        {
            let dir = temp_test_dir("incr_fp_provide");
            let main_f = dir.join("main.ichor");
            let cache_dir = dir.join(".ichor-cache");
            let opts = FrontendCheckOptions {
                cache_dir: Some(cache_dir),
                ..Default::default()
            };

            let good = "effect Logger { fn log(x: i64); }\n\
                        struct Console {}\n\
                        impl Logger for Console {\n\
                            fn log(x: i64) { println_i64(x); }\n\
                        }\n\
                        fn run_logged() needs Logger { Logger::log(1); }\n\
                        fn f() {\n\
                            let c = Console {};\n\
                            provide Logger = c {\n\
                                run_logged();\n\
                            }\n\
                        }\n\
                        fn main() { f(); }\n";
            let bad = "effect Logger { fn log(x: i64); }\n\
                       struct Console {}\n\
                       impl Logger for Console {\n\
                           fn log(x: i64) { println_i64(x); }\n\
                       }\n\
                       fn run_logged() needs Logger { Logger::log(1); }\n\
                       fn f() {\n\
                           let c = Console {};\n\
                           provide UnknownEffect = c {\n\
                               run_logged();\n\
                           }\n\
                       }\n\
                       fn main() { f(); }\n";

            std::fs::write(&main_f, good).unwrap();
            let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);

            std::fs::write(&main_f, bad).unwrap();
            let out2 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(out2.stats.disk_cache_loaded);
            assert!(
                !out2.diagnostics.is_empty(),
                "Provide key path edit must invalidate cache and report diagnostics"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }

        // 3. PathCall type_args edit (verified on AST fingerprinting directly + incremental check)
        {
            use ichor_ast::*;
            use ichor_span::Span;

            let make_fn = |ta: TypeArg| FnDef {
                attrs: Vec::new(),
                visibility: Visibility::Private,
                is_unsafe: false,
                is_async: false,
                is_const: false,
                name: "caller".to_string(),
                generics: Vec::new(),
                params: Vec::new(),
                return_type: None,
                fails: Vec::new(),
                needs: Vec::new(),
                where_bounds: Vec::new(),
                body: Block {
                    stmts: Vec::new(),
                    tail_expr: Some(Box::new(Expr {
                        module_id: ModuleId::ROOT,
                        id: LocalExprId(0),
                        kind: ExprKind::PathCall {
                            path: vec!["util".to_string(), "id".to_string()],
                            type_args: vec![ta],
                            args: vec![Expr {
                                module_id: ModuleId::ROOT,
                                id: LocalExprId(1),
                                kind: ExprKind::IntLit(1),
                                span: Span::new(10, 11),
                            }],
                        },
                        span: Span::new(0, 12),
                    })),
                    span: Span::new(0, 15),
                },
                span: Span::new(0, 20),
            };

            let fp_i64 = fingerprint_fn_body(&make_fn(TypeArg::Type(TypeExpr {
                kind: TypeExprKind::Named("i64".to_string()),
                span: Span::new(1, 4),
            })));
            let fp_bool = fingerprint_fn_body(&make_fn(TypeArg::Type(TypeExpr {
                kind: TypeExprKind::Named("bool".to_string()),
                span: Span::new(1, 5),
            })));
            let fp_const = fingerprint_fn_body(&make_fn(TypeArg::ConstInt(4)));
            assert_ne!(fp_i64, fp_bool, "PathCall type_args Type change must alter fingerprint");
            assert_ne!(fp_i64, fp_const, "PathCall type_args ConstInt vs Type must alter fingerprint");
        }
    }

    #[test]
    fn incremental_cache_invalidates_on_visibility_and_where_bounds_edits() {
        // Cross-module visibility edit: changing `pub fn secret` to `fn secret` must change
        // helper's ModuleSignature fingerprint, invalidate NameResolution & ModuleNameResolution,
        // and re-typecheck `secret`.
        {
            let dir = temp_test_dir("incr_sig_visibility");
            let helper = dir.join("helper.ichor");
            let main_f = dir.join("main.ichor");
            let cache_dir = dir.join(".ichor-cache");
            let opts = FrontendCheckOptions {
                cache_dir: Some(cache_dir.clone()),
                ..Default::default()
            };

            std::fs::write(&helper, "pub fn secret(x: i64) -> i64 {\n    return x + 1;\n}\n").unwrap();
            std::fs::write(
                &main_f,
                "import helper;\nfn main() {\n    let v = secret(5);\n    println_i64(v);\n}\n",
            )
            .unwrap();

            let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
            let helper_canon = std::fs::canonicalize(&helper).unwrap();
            let helper_id = out1.module_ids[&helper_canon];
            let frontend1 = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);
            let sig_fp1 = frontend1.module_signature_fingerprint(helper_id).unwrap();

            // Change only visibility from `pub` to private
            std::fs::write(&helper, "fn secret(x: i64) -> i64 {\n    return x + 1;\n}\n").unwrap();
            let frontend2 = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);
            let out2 = frontend2.check_project(&main_f, &default_resolve_import, &opts);
            assert!(out2.stats.disk_cache_loaded);
            let sig_fp2 = frontend2.module_signature_fingerprint(helper_id).unwrap();
            assert_ne!(
                sig_fp1, sig_fp2,
                "visibility edit in helper must change ModuleSignature fingerprint"
            );
            assert!(
                out2.stats
                    .reexecuted_queries
                    .contains(&QueryKey::ModuleNameResolution(out2.entry_id)),
                "visibility edit in helper must invalidate caller ModuleNameResolution, got {:?}",
                out2.stats.reexecuted_queries
            );
            assert!(
                out2.stats
                    .reexecuted_typecheck_fns()
                    .iter()
                    .any(|(_, name)| name == "secret"),
                "visibility edit must re-typecheck `secret`"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }

        // Cross-module where_bounds edit: changing `where_bounds` must change helper's
        // ModuleSignature fingerprint, invalidate caller ModuleNameResolution, and re-typecheck `id`.
        {
            let dir = temp_test_dir("incr_sig_where_bounds");
            let helper = dir.join("helper.ichor");
            let main_f = dir.join("main.ichor");
            let cache_dir = dir.join(".ichor-cache");
            let opts = FrontendCheckOptions {
                cache_dir: Some(cache_dir.clone()),
                ..Default::default()
            };

            std::fs::write(
                &helper,
                "pub fn id<T>(x: T) -> T where T: Copy {\n    return x;\n}\n",
            )
            .unwrap();
            std::fs::write(
                &main_f,
                "import helper;\nfn main() {\n    let v = id(5);\n    println_i64(v);\n}\n",
            )
            .unwrap();

            let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
            assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
            let helper_canon = std::fs::canonicalize(&helper).unwrap();
            let helper_id = out1.module_ids[&helper_canon];
            let frontend1 = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);
            let sig_fp1 = frontend1.module_signature_fingerprint(helper_id).unwrap();

            // Change only `where_bounds` from `Copy` to `Clone`
            std::fs::write(
                &helper,
                "pub fn id<T>(x: T) -> T where T: Clone {\n    return x;\n}\n",
            )
            .unwrap();
            let frontend2 = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);
            let out2 = frontend2.check_project(&main_f, &default_resolve_import, &opts);
            assert!(out2.stats.disk_cache_loaded);
            let sig_fp2 = frontend2.module_signature_fingerprint(helper_id).unwrap();
            assert_ne!(
                sig_fp1, sig_fp2,
                "where_bounds edit in helper must change ModuleSignature fingerprint"
            );
            assert!(
                out2.stats
                    .reexecuted_queries
                    .contains(&QueryKey::ModuleSignature(helper_id)),
                "where_bounds edit in helper must re-execute ModuleSignature, got {:?}",
                out2.stats.reexecuted_queries
            );
            let cached_sig = frontend2.module_signature(helper_id).unwrap();
            let id_sig = cached_sig
                .fn_sigs
                .iter()
                .find(|f| f.name == "id")
                .expect("expected `id` in cached fn_sigs");
            assert_eq!(
                id_sig.where_bounds,
                vec![("T".to_string(), vec![vec!["Clone".to_string()]])]
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn hash_pattern_is_span_independent_and_distinguishes_all_variants() {
        use crate::fingerprint::hash_pattern;
        use ichor_ast::{Pattern, PatternKind};
        use ichor_span::Span;

        let fp_of = |kind: PatternKind, span: Span| -> Fingerprint {
            let mut h = Hasher128::new();
            hash_pattern(&mut h, &Pattern { kind, span });
            h.finish()
        };

        // Span independence
        let p1 = fp_of(
            PatternKind::Binding {
                name: "x".to_string(),
                mutable: false,
            },
            Span::new(0, 1),
        );
        let p2 = fp_of(
            PatternKind::Binding {
                name: "x".to_string(),
                mutable: false,
            },
            Span::new(100, 101),
        );
        assert_eq!(p1, p2, "hash_pattern must be span-independent");

        // Mutability sensitivity
        let p_mut = fp_of(
            PatternKind::Binding {
                name: "x".to_string(),
                mutable: true,
            },
            Span::new(0, 1),
        );
        assert_ne!(p1, p_mut);

        // FloatLit uses to_bits() (-0.0 vs +0.0 differ)
        let f_pos = fp_of(PatternKind::FloatLit(0.0), Span::dummy());
        let f_neg = fp_of(PatternKind::FloatLit(-0.0), Span::dummy());
        assert_ne!(f_pos, f_neg);

        // StructVariant has_rest and field pattern sensitivity
        let sv1 = fp_of(
            PatternKind::StructVariant {
                path: vec!["S".to_string()],
                fields: vec![("a".to_string(), None)],
                has_rest: false,
            },
            Span::dummy(),
        );
        let sv2 = fp_of(
            PatternKind::StructVariant {
                path: vec!["S".to_string()],
                fields: vec![("a".to_string(), None)],
                has_rest: true,
            },
            Span::dummy(),
        );
        let sv3 = fp_of(
            PatternKind::StructVariant {
                path: vec!["S".to_string()],
                fields: vec![(
                    "a".to_string(),
                    Some(Pattern {
                        kind: PatternKind::Wildcard,
                        span: Span::dummy(),
                    }),
                )],
                has_rest: false,
            },
            Span::dummy(),
        );
        assert_ne!(sv1, sv2);
        assert_ne!(sv1, sv3);
    }

    #[test]
    fn sharded_single_fn_body_edit_writes_only_one_shard_and_resolves_symbols_at_most_once() {
        let dir = temp_test_dir("sharded_single_write");
        let cache_dir = dir.join(".ichor-cache");
        let mod_a = dir.join("mod_a.ichor");
        let mod_b = dir.join("mod_b.ichor");
        let mod_c = dir.join("mod_c.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(&mod_a, "fn fa(x: i64) -> i64 { return x + 1; }\n").unwrap();
        std::fs::write(&mod_b, "fn fb(x: i64) -> i64 { return x + 2; }\n").unwrap();
        std::fs::write(&mod_c, "fn fc(x: i64) -> i64 { return x + 3; }\n").unwrap();
        std::fs::write(
            &main_f,
            "import mod_a;\nimport mod_b;\nimport mod_c;\nfn main() { let _ = fa(1) + fb(2) + fc(3); }\n",
        )
        .unwrap();

        let opts = FrontendCheckOptions::default();

        // Cold run: creates query-index.bin and one shard per module
        let fe1 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out1 = fe1.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        fe1.save_to_dir(&cache_dir).unwrap();

        assert!(cache_dir.join(CACHE_INDEX_FILENAME).is_file());
        let mod_a_id = out1.module_ids[&std::fs::canonicalize(&mod_a).unwrap()];
        let mod_b_id = out1.module_ids[&std::fs::canonicalize(&mod_b).unwrap()];
        let mod_c_id = out1.module_ids[&std::fs::canonicalize(&mod_c).unwrap()];
        let main_id = out1.module_ids[&std::fs::canonicalize(&main_f).unwrap()];

        // Set all shard mtimes back by 10s so we can detect which shard is rewritten
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
        for mid in [mod_a_id, mod_b_id, mod_c_id, main_id] {
            let sp = module_shard_path(&cache_dir, mid);
            assert!(sp.is_file(), "shard for {:?} must exist", mid);
            let f = std::fs::OpenOptions::new().write(true).open(&sp).unwrap();
            f.set_modified(old_time).unwrap();
        }

        // Body-only edit to mod_a
        std::fs::write(&mod_a, "fn fa(x: i64) -> i64 { return x + 42; }\n").unwrap();

        // Warm run from disk
        let fe2 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out2 = fe2.check_project(&main_f, &default_resolve_import, &opts);
        assert!(!out2.stats.disk_cache_fallback);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        assert!(
            fe2.resolve_symbols_calls() <= 1,
            "body-only edit must invoke resolve_symbols_from_signatures at most once, got {}",
            fe2.resolve_symbols_calls()
        );
        fe2.save_to_dir(&cache_dir).unwrap();

        // Only mod_a's shard should have been rewritten (newer mtime); others untouched
        let mod_a_mtime = std::fs::metadata(module_shard_path(&cache_dir, mod_a_id))
            .unwrap()
            .modified()
            .unwrap();
        assert!(
            mod_a_mtime > old_time,
            "edited module shard must be rewritten"
        );
        for untouched in [mod_b_id, mod_c_id, main_id] {
            let mtime = std::fs::metadata(module_shard_path(&cache_dir, untouched))
                .unwrap()
                .modified()
                .unwrap();
            assert_eq!(
                mtime, old_time,
                "untouched module shard {:?} must not be rewritten on single-fn edit",
                untouched
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_module_shard_recovers_cleanly_while_siblings_stay_green() {
        let dir = temp_test_dir("corrupt_shard_recover");
        let cache_dir = dir.join(".ichor-cache");
        let mod_a = dir.join("mod_a.ichor");
        let mod_b = dir.join("mod_b.ichor");
        let main_f = dir.join("main.ichor");

        std::fs::write(&mod_a, "fn fa(x: i64) -> i64 { return x + 1; }\n").unwrap();
        std::fs::write(&mod_b, "fn fb(x: i64) -> i64 { return x + 2; }\n").unwrap();
        std::fs::write(
            &main_f,
            "import mod_a;\nimport mod_b;\nfn main() { let _ = fa(1) + fb(2); }\n",
        )
        .unwrap();

        let opts = FrontendCheckOptions::default();
        let fe1 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out1 = fe1.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty());
        fe1.save_to_dir(&cache_dir).unwrap();

        let mod_a_id = out1.module_ids[&std::fs::canonicalize(&mod_a).unwrap()];
        let mod_b_id = out1.module_ids[&std::fs::canonicalize(&mod_b).unwrap()];

        // Corrupt mod_a's shard and also edit mod_a so its shard is loaded
        let shard_a = module_shard_path(&cache_dir, mod_a_id);
        std::fs::write(&shard_a, b"CORRUPTED_SHARD_PAYLOAD_12345").unwrap();
        std::fs::write(&mod_a, "fn fa(x: i64) -> i64 { return x + 99; }\n").unwrap();

        // Warm run must recover cleanly without panicking and repair shard_a
        let fe2 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out2 = fe2.check_project(&main_f, &default_resolve_import, &opts);
        assert!(!out2.stats.disk_cache_fallback, "index itself is valid");
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        assert!(
            fe2.ensure_parsed_ast_calls() <= 1,
            "only the corrupt/edited module should be parsed, got {}",
            fe2.ensure_parsed_ast_calls()
        );
        fe2.save_to_dir(&cache_dir).unwrap();

        // Verify repaired shard_a and untouched shard_b both decode cleanly
        assert!(load_module_shard(&shard_a, "0.1.0", mod_a_id).is_ok());
        assert!(
            load_module_shard(&module_shard_path(&cache_dir, mod_b_id), "0.1.0", mod_b_id).is_ok()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_query_cache_bin_without_index_falls_back_cleanly() {
        let dir = temp_test_dir("legacy_cache_fallback");
        let cache_dir = dir.join(".ichor-cache");
        let main_f = dir.join("main.ichor");
        std::fs::write(&main_f, "fn main() {}\n").unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();
        // Write a legacy monolithic query-cache.bin with no query-index.bin
        std::fs::write(cache_dir.join(LEGACY_CACHE_FILENAME), b"ICHRQC01legacy_bytes").unwrap();

        let opts = FrontendCheckOptions::default();
        let fe = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out = fe.check_project(&main_f, &default_resolve_import, &opts);
        assert!(
            out.stats.disk_cache_fallback,
            "missing query-index.bin with legacy query-cache.bin must trigger clean fallback"
        );

        // Also test an index with an outdated format version (v6)
        let mut stale_index = Vec::new();
        stale_index.extend_from_slice(b"ICHRQC01");
        stale_index.extend_from_slice(&6u32.to_le_bytes());
        stale_index.extend_from_slice(&[0u8; 32]);
        std::fs::write(cache_dir.join(CACHE_INDEX_FILENAME), &stale_index).unwrap();

        let fe2 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out2 = fe2.check_project(&main_f, &default_resolve_import, &opts);
        assert!(
            out2.stats.disk_cache_fallback,
            "old CACHE_FORMAT_VERSION in query-index.bin must trigger clean fallback"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_overlay_bypasses_mtime_size_fast_path() {
        let dir = temp_test_dir("overlay_bypasses_mtime");
        let cache_dir = dir.join(".ichor-cache");
        let main_f = dir.join("main.ichor");
        std::fs::write(&main_f, "fn main() { let x: i64 = 1; }\n").unwrap();

        // Backdate disk file mtime by 5s so the >= 1s age guard for (mtime, size) fast path is active
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(5);
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&main_f)
                .unwrap();
            f.set_modified(old_time).unwrap();
        }

        let opts = FrontendCheckOptions::default();
        let fe = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out1 = fe.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);

        // Set an in-memory overlay with a type error while disk file's (mtime, size) is unchanged
        fe.set_source_overlay(&main_f, "fn main() { let x: i64 = true; }\n".to_string());
        fe.next_revision();
        let out2 = fe.check_project(&main_f, &default_resolve_import, &opts);
        assert!(
            !out2.diagnostics.is_empty(),
            "source overlay must bypass (mtime, size) fast path and surface diagnostics"
        );

        // Removing the overlay must restore clean diagnostics from disk
        fe.remove_source_overlay(&main_f);
        fe.next_revision();
        let out3 = fe.check_project(&main_f, &default_resolve_import, &opts);
        assert!(
            out3.diagnostics.is_empty(),
            "removing overlay must restore clean disk check, got {:?}",
            out3.diagnostics
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn thirty_module_single_fn_edit_skips_green_modules_and_defers_cap_summary() {
        let dir = temp_test_dir("thirty_mod_green_skip_cap_defer");
        let cache_dir = dir.join(".ichor-cache");
        let mut imports = String::new();
        let mut calls = String::new();
        let mut mod_paths = Vec::new();
        for m in 0..30 {
            let mp = dir.join(format!("mod_{m}.ichor"));
            let mut src = String::new();
            for f in 0..5 {
                src.push_str(&format!(
                    "fn mod_{m}_fn_{f}(x: i64) -> i64 {{ return x + {}; }}\n",
                    m * 5 + f + 1
                ));
            }
            std::fs::write(&mp, src).unwrap();
            mod_paths.push(mp);
            imports.push_str(&format!("import mod_{m};\n"));
            calls.push_str(&format!("    acc = acc + mod_{m}_fn_0(acc);\n"));
        }
        let main_f = dir.join("main.ichor");
        std::fs::write(
            &main_f,
            format!("{imports}fn main() {{ let mut acc: i64 = 1;\n{calls}}}\n"),
        )
        .unwrap();

        let opts = FrontendCheckOptions::default();
        let fe1 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out1 = fe1.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        fe1.save_to_dir(&cache_dir).unwrap();

        let index_path = cache_dir.join(CACHE_INDEX_FILENAME);
        let delta_path = cache_dir.join(CACHE_DELTA_FILENAME);
        assert!(index_path.is_file());
        assert!(!delta_path.is_file(), "initial save compacts to query-index.bin");

        // Backdate query-index.bin so we can assert it is NOT rewritten on a 1-fn edit.
        let old_time = std::time::SystemTime::now() - std::time::Duration::from_secs(10);
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&index_path)
                .unwrap();
            f.set_modified(old_time).unwrap();
        }

        // Edit 1 function body in mod_0 only.
        let mod0_id = out1.module_ids[&std::fs::canonicalize(&mod_paths[0]).unwrap()];
        let mut edited_src = String::from("fn mod_0_fn_0(x: i64) -> i64 { return x + 999; }\n");
        for f in 1..5 {
            edited_src.push_str(&format!(
                "fn mod_0_fn_{f}(x: i64) -> i64 {{ return x + {}; }}\n",
                f + 1
            ));
        }
        std::fs::write(&mod_paths[0], edited_src).unwrap();

        let fe2 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out2 = fe2.check_project(&main_f, &default_resolve_import, &opts);
        assert!(!out2.stats.disk_cache_fallback);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);

        // Only mod_0_fn_0 in mod_0 must execute TypecheckFnBody.
        let reexec_fns = out2.stats.reexecuted_typecheck_fns();
        assert_eq!(
            reexec_fns,
            vec![(mod0_id, "mod_0_fn_0".to_string())],
            "expected only mod_0_fn_0 to re-typecheck, got {:?}",
            reexec_fns
        );

        // Deferred CachedCapabilitySummary: zero cap summaries deserialized from disk during check_project!
        assert_eq!(
            fe2.cap_summary_loads(),
            0,
            "green module CachedCapabilitySummary payloads must not be deserialized during check_project"
        );

        // Explicitly requesting module_signature on a green module loads its deferred cap_summary on demand.
        let mod1_id = out1.module_ids[&std::fs::canonicalize(&mod_paths[1]).unwrap()];
        let mod1_sig = fe2.module_signature(mod1_id).unwrap();
        assert_eq!(mod1_sig.fn_sigs.len(), 5);
        assert_eq!(fe2.cap_summary_loads(), 1);

        // save_to_dir writes compact query-cache.delta without rewriting query-index.bin.
        fe2.save_to_dir(&cache_dir).unwrap();
        assert!(delta_path.is_file(), "1-fn edit must write query-cache.delta");
        let index_mtime = std::fs::metadata(&index_path).unwrap().modified().unwrap();
        assert_eq!(
            index_mtime, old_time,
            "query-index.bin must not be rewritten on a single-fn delta edit"
        );

        // Reloading replays query-cache.delta cleanly with zero fallback and zero re-execution.
        let fe3 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out3 = fe3.check_project(&main_f, &default_resolve_import, &opts);
        assert!(!out3.stats.disk_cache_fallback);
        assert!(out3.diagnostics.is_empty(), "{:?}", out3.diagnostics);
        assert!(
            out3.stats.reexecuted_typecheck_fns().is_empty(),
            "warm rebuild after delta replay must re-execute zero functions"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delta_cache_compaction_and_corrupt_or_deleted_delta_fallback() {
        let dir = temp_test_dir("delta_compact_and_corrupt");
        let cache_dir = dir.join(".ichor-cache");
        let mut imports = String::new();
        let mut calls = String::new();
        let mut mod_paths = Vec::new();
        for m in 0..6 {
            let mp = dir.join(format!("m{m}.ichor"));
            std::fs::write(&mp, format!("fn f{m}(x: i64) -> i64 {{ return x + {m}; }}\n")).unwrap();
            mod_paths.push(mp);
            imports.push_str(&format!("import m{m};\n"));
            calls.push_str(&format!("    acc = acc + f{m}(acc);\n"));
        }
        let main_f = dir.join("main.ichor");
        std::fs::write(
            &main_f,
            format!("{imports}fn main() {{ let mut acc: i64 = 1;\n{calls}}}\n"),
        )
        .unwrap();

        let opts = FrontendCheckOptions::default();
        let fe0 = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out0 = fe0.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out0.diagnostics.is_empty());
        fe0.save_to_dir(&cache_dir).unwrap();

        let index_path = cache_dir.join(CACHE_INDEX_FILENAME);
        let delta_path = cache_dir.join(CACHE_DELTA_FILENAME);
        assert!(index_path.is_file());
        assert!(!delta_path.is_file());

        // Perform DELTA_COMPACT_MAX_REVISIONS - 1 single-module edits: delta exists, no compaction yet.
        for rev in 1..DELTA_COMPACT_MAX_REVISIONS {
            std::fs::write(
                &mod_paths[0],
                format!("fn f0(x: i64) -> i64 {{ return x + {}; }}\n", rev + 10),
            )
            .unwrap();
            let fe = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
            let out = fe.check_project(&main_f, &default_resolve_import, &opts);
            assert!(!out.stats.disk_cache_fallback);
            assert!(out.diagnostics.is_empty());
            fe.save_to_dir(&cache_dir).unwrap();
            assert!(
                delta_path.is_file(),
                "delta rev {rev} should write query-cache.delta before compaction threshold"
            );
        }

        // Next edit hits DELTA_COMPACT_MAX_REVISIONS: compacts into query-index.bin and removes delta.
        std::fs::write(
            &mod_paths[0],
            "fn f0(x: i64) -> i64 { return x + 999; }\n",
        )
        .unwrap();
        let fe_compact = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out_compact = fe_compact.check_project(&main_f, &default_resolve_import, &opts);
        assert!(!out_compact.stats.disk_cache_fallback);
        assert!(out_compact.diagnostics.is_empty());
        fe_compact.save_to_dir(&cache_dir).unwrap();
        assert!(index_path.is_file());
        assert!(
            !delta_path.is_file(),
            "compaction must remove query-cache.delta after folding into query-index.bin"
        );

        // Create one fresh delta, then corrupt it -> load_or_new must fall back cleanly without panicking.
        std::fs::write(
            &mod_paths[0],
            "fn f0(x: i64) -> i64 { return x + 1001; }\n",
        )
        .unwrap();
        let fe_d = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let _ = fe_d.check_project(&main_f, &default_resolve_import, &opts);
        fe_d.save_to_dir(&cache_dir).unwrap();
        assert!(delta_path.is_file());

        std::fs::write(&delta_path, b"CORRUPT_DELTA_BYTES").unwrap();
        let fe_corrupt = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out_corrupt = fe_corrupt.check_project(&main_f, &default_resolve_import, &opts);
        assert!(
            out_corrupt.stats.disk_cache_fallback,
            "corrupt query-cache.delta must trigger clean fallback"
        );
        assert!(out_corrupt.diagnostics.is_empty());

        // Delete query-cache.delta -> load_or_new loads base query-index.bin cleanly without panicking.
        std::fs::remove_file(&delta_path).unwrap();
        let fe_deleted = IncrementalFrontend::load_or_new(&cache_dir, "0.1.0");
        let out_deleted = fe_deleted.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out_deleted.diagnostics.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_cache_invalidates_on_const_value_edit() {
        let dir = temp_test_dir("incr_sig_const_init");
        let helper = dir.join("helper.ichor");
        let main_f = dir.join("main.ichor");
        let cache_dir = dir.join(".ichor-cache");
        let opts = FrontendCheckOptions {
            cache_dir: Some(cache_dir.clone()),
            ..Default::default()
        };

        std::fs::write(&helper, "const MAGIC: i64 = 42;\n").unwrap();
        std::fs::write(
            &main_f,
            "import helper;\nfn main() {\n    println_i64(MAGIC);\n}\n",
        )
        .unwrap();

        let out1 = check_project_incremental(&main_f, &default_resolve_import, &opts);
        assert!(out1.diagnostics.is_empty(), "{:?}", out1.diagnostics);
        let helper_canon = std::fs::canonicalize(&helper).unwrap();
        let helper_id = out1.module_ids[&helper_canon];
        let frontend1 = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);
        let sig_fp1 = frontend1.module_signature_fingerprint(helper_id).unwrap();
        let sig1 = frontend1.module_signature(helper_id).unwrap();
        assert_eq!(sig1.consts.len(), 1);
        let init_fp1 = sig1.consts[0].init_fingerprint;

        // Change only the constant's value (keep name and type identical)
        std::fs::write(&helper, "const MAGIC: i64 = 99;\n").unwrap();
        let frontend2 = IncrementalFrontend::load_or_new(&cache_dir, &opts.compiler_version);
        let out2 = frontend2.check_project(&main_f, &default_resolve_import, &opts);
        assert!(out2.stats.disk_cache_loaded);
        assert!(out2.diagnostics.is_empty(), "{:?}", out2.diagnostics);
        let sig_fp2 = frontend2.module_signature_fingerprint(helper_id).unwrap();
        let sig2 = frontend2.module_signature(helper_id).unwrap();
        assert_eq!(sig2.consts.len(), 1);
        let init_fp2 = sig2.consts[0].init_fingerprint;

        assert_ne!(
            init_fp1, init_fp2,
            "const value edit must change CachedConstSig.init_fingerprint"
        );
        assert_ne!(
            sig_fp1, sig_fp2,
            "const value edit must change ModuleSignature fingerprint"
        );
        assert!(
            out2.stats
                .reexecuted_queries
                .contains(&QueryKey::ModuleSignature(helper_id)),
            "const value edit must re-execute ModuleSignature, got {:?}",
            out2.stats.reexecuted_queries
        );
        assert!(
            out2.stats
                .reexecuted_queries
                .contains(&QueryKey::ModuleNameResolution(out2.entry_id)),
            "const value edit must invalidate dependent ModuleNameResolution, got {:?}",
            out2.stats.reexecuted_queries
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
