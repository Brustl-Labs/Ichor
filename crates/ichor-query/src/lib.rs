pub mod cache;
pub mod engine;
pub mod fingerprint;
pub mod pipeline;

pub use cache::{
    load_disk_cache, save_disk_cache, CacheLoadError, CachedFnSig, CachedModuleSignature,
    CachedStaticSig, DiskCacheData, CACHE_FILENAME, CACHE_FORMAT_VERSION, CACHE_MAGIC,
};
pub use engine::{MemoMeta, ModuleId, QueryCycleError, QueryKey, QueryRuntime, QueryStats, Revision};
pub use fingerprint::{
    fingerprint_bytes, fingerprint_diagnostics, fingerprint_fn_body, fingerprint_static_init,
    fingerprint_str, Fingerprint, Hasher128,
};
pub use pipeline::{
    check_project_incremental, default_resolve_import, FrontendCheckOptions, FrontendCheckOutput,
    FrontendTimings, ImportResolver, IncrementalFrontend, ModuleGraphDiscovery, SOURCE_EXTENSION,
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
}
