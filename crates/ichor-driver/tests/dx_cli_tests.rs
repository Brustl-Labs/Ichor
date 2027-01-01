mod common;

use std::fs;
use std::process::Command;

use common::{fresh_dir, run_ichor};
use ichor_driver::ExecCommandExt;
use serde_json::Value;

// =========================================================================
// AC 1: `ichor new hello` -> `ichor test` and `ichor run` succeed immediately
// =========================================================================

#[test]
fn new_binary_project_tests_and_runs_immediately() {
    let base = fresh_dir("new_bin");
    let out = run_ichor(&base, &["new", "hello"]);
    assert!(
        out.status.success(),
        "ichor new hello failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let proj = base.join("hello");
    assert!(proj.join("ichor.toml").is_file());
    assert!(proj.join("src/main.ichor").is_file());
    assert!(proj.join("tests/basic_test.ichor").is_file());
    assert!(proj.join("AGENTS.md").is_file());

    let test_out = run_ichor(&proj, &["test"]);
    assert!(
        test_out.status.success(),
        "ichor test failed: {}",
        String::from_utf8_lossy(&test_out.stderr)
    );
    let test_stdout = String::from_utf8_lossy(&test_out.stdout);
    assert!(
        test_stdout.contains("1 test binary(ies) passed"),
        "unexpected test stdout: {}",
        test_stdout
    );

    let run_out = run_ichor(&proj, &["run"]);
    assert!(
        run_out.status.success(),
        "ichor run failed: {}",
        String::from_utf8_lossy(&run_out.stderr)
    );
    let run_stdout = String::from_utf8_lossy(&run_out.stdout);
    assert_eq!(run_stdout.trim(), "42");

    let _ = fs::remove_dir_all(&base);
}

// =========================================================================
// AC 2: `ichor new --lib mylib` and `ichor new --workspace myws` + `--name`
// =========================================================================

#[test]
fn new_lib_and_workspace_and_custom_name() {
    let base = fresh_dir("new_lib_ws");

    // Library project with flag before path
    let out_lib = run_ichor(&base, &["new", "--lib", "mylib", "--name", "custom_lib"]);
    assert!(
        out_lib.status.success(),
        "ichor new --lib failed: {}",
        String::from_utf8_lossy(&out_lib.stderr)
    );
    let lib_dir = base.join("mylib");
    let manifest_txt = fs::read_to_string(lib_dir.join("ichor.toml")).unwrap();
    assert!(manifest_txt.contains("name = \"custom_lib\""));
    assert!(manifest_txt.contains("entry = \"src/lib.ichor\""));
    assert!(lib_dir.join("src/lib.ichor").is_file());
    assert!(lib_dir.join("tests/basic_test.ichor").is_file());

    let lib_test = run_ichor(&lib_dir, &["test"]);
    assert!(
        lib_test.status.success(),
        "ichor test in lib failed: {}",
        String::from_utf8_lossy(&lib_test.stderr)
    );

    // Workspace project
    let out_ws = run_ichor(&base, &["new", "--workspace", "myws"]);
    assert!(
        out_ws.status.success(),
        "ichor new --workspace failed: {}",
        String::from_utf8_lossy(&out_ws.stderr)
    );
    let ws_dir = base.join("myws");
    assert!(ws_dir.join("ichor.toml").is_file());
    assert!(ws_dir.join("pkg/myws_core/src/lib.ichor").is_file());
    assert!(ws_dir.join("apps/myws/src/main.ichor").is_file());

    let ws_test = run_ichor(&ws_dir, &["test", "--workspace"]);
    assert!(
        ws_test.status.success(),
        "ichor test --workspace failed: {}",
        String::from_utf8_lossy(&ws_test.stderr)
    );

    let ws_build = run_ichor(&ws_dir, &["build", "--workspace"]);
    assert!(
        ws_build.status.success(),
        "ichor build --workspace failed: {}",
        String::from_utf8_lossy(&ws_build.stderr)
    );
    assert!(ws_dir.join("ichor.lock").is_file());

    let ws_run = run_ichor(&ws_dir, &["run"]);
    assert!(
        ws_run.status.success(),
        "ichor run in workspace failed: {}",
        String::from_utf8_lossy(&ws_run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ws_run.stdout).trim(), "42");

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn new_refuses_non_empty_dir_unless_forced() {
    let base = fresh_dir("new_overwrite");
    let target = base.join("existing");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep.txt"), "important").unwrap();

    let out = run_ichor(&base, &["new", "existing"]);
    assert!(!out.status.success(), "expected non-empty dir refusal");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("not empty") && err.contains("--force"),
        "expected helpful refusal message, got: {}",
        err
    );

    let forced = run_ichor(&base, &["new", "existing", "--force", "--no-agents"]);
    assert!(
        forced.status.success(),
        "expected --force to succeed: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    assert!(target.join("ichor.toml").is_file());
    assert!(!target.join("AGENTS.md").exists());

    // Missing target path fails cleanly
    let missing = run_ichor(&base, &["new"]);
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("missing target directory"));

    let _ = fs::remove_dir_all(&base);
}

// =========================================================================
// AC 3: `ichor guide list` and `ichor guide <topic>` offline & `--json`
// =========================================================================

#[test]
fn guide_list_topic_and_json_work_offline() {
    let base = fresh_dir("guide");

    let list_out = run_ichor(&base, &["guide", "list"]);
    assert!(list_out.status.success());
    let list_txt = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_txt.contains("quickstart"));
    assert!(list_txt.contains("ownership"));
    assert!(list_txt.contains("cli"));

    let list_json_out = run_ichor(&base, &["guide", "list", "--json"]);
    assert!(list_json_out.status.success());
    let list_val: Value =
        serde_json::from_slice(&list_json_out.stdout).expect("valid guide list JSON");
    assert_eq!(list_val["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
    let topics = list_val["topics"].as_array().expect("topics array");
    assert!(topics.len() >= 8);

    let topic_out = run_ichor(&base, &["guide", "ownership"]);
    assert!(topic_out.status.success());
    let topic_txt = String::from_utf8_lossy(&topic_out.stdout);
    assert!(topic_txt.contains("Ownership and Borrowing"));
    assert!(topic_txt.contains("E0301"));

    let topic_json_out = run_ichor(&base, &["guide", "ownership", "--json"]);
    assert!(topic_json_out.status.success());
    let topic_val: Value =
        serde_json::from_slice(&topic_json_out.stdout).expect("valid guide topic JSON");
    assert_eq!(topic_val["slug"].as_str(), Some("ownership"));
    assert!(topic_val["sections"].as_array().unwrap().len() >= 3);
    assert!(topic_val["markdown"].as_str().unwrap().contains("NLL"));

    // Unknown topic exits non-zero with suggestion
    let bad = run_ichor(&base, &["guide", "ownershp"]);
    assert!(!bad.status.success());
    let bad_err = String::from_utf8_lossy(&bad.stderr);
    assert!(bad_err.contains("unknown guide topic"));
    assert!(bad_err.contains("ownership"));

    let _ = fs::remove_dir_all(&base);
}

// =========================================================================
// AC 4 & AC 5: Compiler-backed `ichor map` and `ichor show` + error handling
// =========================================================================

#[test]
fn map_and_show_return_accurate_signatures_docs_and_json() {
    let base = fresh_dir("map_show");
    let out = run_ichor(&base, &["new", "--lib", "geom"]);
    assert!(out.status.success());
    let proj = base.join("geom");

    // `ichor map --sig`
    let map_out = run_ichor(&proj, &["map", "--sig"]);
    assert!(
        map_out.status.success(),
        "ichor map --sig failed: {}",
        String::from_utf8_lossy(&map_out.stderr)
    );
    let map_txt = String::from_utf8_lossy(&map_out.stdout);
    assert!(map_txt.contains("fn add(a: i64, b: i64) -> i64"));
    assert!(map_txt.contains("fn pair_sum(p: &Pair) -> i64"));
    assert!(map_txt.contains("struct Pair { left: i64, right: i64 }"));

    // `ichor map --sig --json`
    let map_json_out = run_ichor(&proj, &["map", "--sig", "--json"]);
    assert!(map_json_out.status.success());
    let map_val: Value = serde_json::from_slice(&map_json_out.stdout).expect("valid map JSON");
    let modules = map_val["modules"].as_array().expect("modules array");
    let lib_mod = modules
        .iter()
        .find(|m| m["module"].as_str() == Some("src::lib"))
        .expect("src::lib module in map");
    let items = lib_mod["items"].as_array().unwrap();
    let add_item = items
        .iter()
        .find(|it| it["name"].as_str() == Some("add"))
        .expect("add fn in src::lib");
    assert_eq!(
        add_item["signature"].as_str(),
        Some("fn add(a: i64, b: i64) -> i64")
    );
    assert_eq!(
        add_item["docs"].as_str(),
        Some("Adds two 64-bit signed integers.")
    );
    assert!(add_item["span"]["start_line"].as_u64().unwrap() > 0);

    // `ichor show add --docs --source`
    let show_out = run_ichor(&proj, &["show", "add", "--docs", "--source"]);
    assert!(
        show_out.status.success(),
        "ichor show add failed: {}",
        String::from_utf8_lossy(&show_out.stderr)
    );
    let show_txt = String::from_utf8_lossy(&show_out.stdout);
    assert!(show_txt.contains("fn add(a: i64, b: i64) -> i64"));
    assert!(show_txt.contains("Adds two 64-bit signed integers."));
    assert!(show_txt.contains("return a + b;"));

    // `ichor show Pair.left --docs --json`
    let field_json_out = run_ichor(&proj, &["show", "Pair.left", "--docs", "--json"]);
    assert!(
        field_json_out.status.success(),
        "ichor show Pair.left failed: {}",
        String::from_utf8_lossy(&field_json_out.stderr)
    );
    let field_val: Value =
        serde_json::from_slice(&field_json_out.stdout).expect("valid show field JSON");
    let first = &field_val["matches"][0];
    assert_eq!(first["kind"].as_str(), Some("field"));
    assert_eq!(first["signature"].as_str(), Some("Pair.left: i64"));
    assert_eq!(first["docs"].as_str(), Some("First coordinate."));

    // `ichor map std::collections::vec --sig --json` and `ichor show vec_new --json`
    let std_map = run_ichor(&proj, &["map", "std::collections::vec", "--sig", "--json"]);
    assert!(
        std_map.status.success(),
        "ichor map std::collections::vec failed: {}",
        String::from_utf8_lossy(&std_map.stderr)
    );
    let std_val: Value = serde_json::from_slice(&std_map.stdout).expect("valid std map JSON");
    assert!(std_val["modules"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|it| it["name"].as_str() == Some("vec_new")));

    let std_show = run_ichor(&proj, &["show", "vec_new", "--json"]);
    assert!(
        std_show.status.success(),
        "ichor show vec_new failed: {}",
        String::from_utf8_lossy(&std_show.stderr)
    );
    let std_show_val: Value = serde_json::from_slice(&std_show.stdout).expect("valid std show JSON");
    assert_eq!(
        std_show_val["matches"][0]["signature"].as_str(),
        Some("fn vec_new() -> Vec")
    );

    // Built-in lookup
    let builtin_show = run_ichor(&proj, &["show", "println_i64", "--docs", "--json"]);
    assert!(builtin_show.status.success());
    let builtin_val: Value = serde_json::from_slice(&builtin_show.stdout).unwrap();
    assert_eq!(builtin_val["matches"][0]["kind"].as_str(), Some("builtin"));

    // Error handling: missing map target
    let bad_map = run_ichor(&proj, &["map", "does_not_exist.ichor"]);
    assert!(!bad_map.status.success());
    assert!(String::from_utf8_lossy(&bad_map.stderr).contains("does not exist"));

    // Error handling: unresolved symbol with near-name suggestion
    let bad_show = run_ichor(&proj, &["show", "pair_sm"]);
    assert!(!bad_show.status.success());
    let bad_show_err = String::from_utf8_lossy(&bad_show.stderr);
    assert!(bad_show_err.contains("unresolved symbol"));
    assert!(bad_show_err.contains("pair_sum"));

    let _ = fs::remove_dir_all(&base);
}

// =========================================================================
// Default profile & --dev: opt_level 0 + Backend::Auto routing & overrides
// =========================================================================

#[test]
fn default_compile_options_and_auto_backend_routing() {
    use ichor_driver::{compile_file, Backend, CompileOptions};

    let defaults = CompileOptions::default();
    assert_eq!(defaults.opt_level, 0);
    assert_eq!(defaults.backend, Backend::Auto);

    let base = fresh_dir("default_profile_driver");

    // 1. Simple integer program -> Backend::Native on Linux x86_64 (Cranelift elsewhere)
    let simple_src = base.join("simple.ichor");
    fs::write(
        &simple_src,
        "fn add(a: i64, b: i64) -> i64 { return a + b; }\n\
         fn main() -> i64 { println_i64(add(20, 22)); return 0; }\n",
    )
    .unwrap();
    let simple_bin = base.join("simple_bin");
    let res = compile_file(
        &simple_src,
        &CompileOptions {
            output_path: Some(simple_bin.clone()),
            ..CompileOptions::default()
        },
    )
    .expect("default compile of simple program should succeed");
    let expected_native = if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        Backend::Native
    } else {
        Backend::Cranelift
    };
    assert_eq!(res.backend_used, Some(expected_native));
    let out = Command::new(&simple_bin)
        .output_retry()
        .expect("run simple_bin");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");

    // 2. f64 program -> falls back cleanly to Backend::Cranelift at default opt_level 0
    let f64_src = base.join("float_prog.ichor");
    fs::write(
        &f64_src,
        "fn main() -> i64 {\n\
         \tlet x: f64 = 1.5 + 2.5;\n\
         \tprintln_f64(x);\n\
         \treturn 0;\n\
         }\n",
    )
    .unwrap();
    let f64_bin = base.join("f64_bin");
    let f64_res = compile_file(
        &f64_src,
        &CompileOptions {
            output_path: Some(f64_bin.clone()),
            ..CompileOptions::default()
        },
    )
    .expect("default compile of f64 program should succeed via Cranelift");
    assert_eq!(f64_res.backend_used, Some(Backend::Cranelift));
    let f64_out = Command::new(&f64_bin)
        .output_retry()
        .expect("run f64_bin");
    assert!(f64_out.status.success());

    // 3. Struct larger than 8 bytes returned by value -> falls back cleanly to Backend::Cranelift
    let struct_src = base.join("large_struct.ichor");
    fs::write(
        &struct_src,
        "struct Pair { a: i64, b: i64 }\n\
         fn make_pair(x: i64, y: i64) -> Pair { return Pair { a: x, b: y }; }\n\
         fn main() -> i64 {\n\
         \tlet p: Pair = make_pair(19, 23);\n\
         \tprintln_i64(p.a + p.b);\n\
         \treturn 0;\n\
         }\n",
    )
    .unwrap();
    let struct_bin = base.join("struct_bin");
    let struct_res = compile_file(
        &struct_src,
        &CompileOptions {
            output_path: Some(struct_bin.clone()),
            ..CompileOptions::default()
        },
    )
    .expect("default compile of >8B struct program should succeed via Cranelift");
    assert_eq!(struct_res.backend_used, Some(Backend::Cranelift));
    let struct_out = Command::new(&struct_bin)
        .output_retry()
        .expect("run struct_bin");
    assert!(struct_out.status.success());
    assert_eq!(String::from_utf8_lossy(&struct_out.stdout).trim(), "42");

    // 4. Backward compatibility: opt_level 2 with Backend::Auto still selects Backend::C
    let opt2_bin = base.join("simple_opt2");
    let opt2_res = compile_file(
        &simple_src,
        &CompileOptions {
            opt_level: 2,
            output_path: Some(opt2_bin.clone()),
            ..CompileOptions::default()
        },
    )
    .expect("opt_level 2 compile should succeed");
    assert_eq!(opt2_res.backend_used, Some(Backend::C));

    // 5. Release profile: opt_level 3 with Backend::Auto selects Backend::Llvm
    let opt3_bin = base.join("simple_opt3");
    let opt3_res = compile_file(
        &simple_src,
        &CompileOptions {
            opt_level: 3,
            output_path: Some(opt3_bin.clone()),
            ..CompileOptions::default()
        },
    )
    .expect("opt_level 3 compile should succeed");
    assert_eq!(opt3_res.backend_used, Some(Backend::Llvm));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn cli_default_dev_release_and_override_profiles() {
    let base = fresh_dir("cli_profiles");

    // Help text & guides reflect updated defaults
    let help = run_ichor(&base, &["--help"]);
    assert!(help.status.success());
    let help_err = String::from_utf8_lossy(&help.stderr);
    assert!(
        help_err.contains("Optimization level (default: 0)"),
        "expected default: 0 in --help, got:\n{}",
        help_err
    );
    assert!(
        help_err.contains("--dev") && help_err.contains("auto backend"),
        "expected updated --dev help text, got:\n{}",
        help_err
    );

    let cli_guide = run_ichor(&base, &["guide", "cli"]);
    assert!(cli_guide.status.success());
    let cli_guide_txt = String::from_utf8_lossy(&cli_guide.stdout);
    assert!(cli_guide_txt.contains("default: `0`"));
    assert!(cli_guide_txt.contains("Native ELF64"));

    let simple_src = base.join("simple.ichor");
    fs::write(
        &simple_src,
        "fn main() -> i64 { println_i64(99); return 0; }\n",
    )
    .unwrap();
    let f64_src = base.join("f64.ichor");
    fs::write(
        &f64_src,
        "fn main() -> i64 { let x: f64 = 3.5; println_f64(x); return 0; }\n",
    )
    .unwrap();

    // Flagless default build -> native-elf64 on Linux x86_64
    let default_bin = base.join("default_bin");
    let default_build = run_ichor(
        &base,
        &[
            "build",
            simple_src.to_str().unwrap(),
            "-o",
            default_bin.to_str().unwrap(),
            "--timings",
        ],
    );
    assert!(
        default_build.status.success(),
        "default build failed: {}",
        String::from_utf8_lossy(&default_build.stderr)
    );
    let default_timings = String::from_utf8_lossy(&default_build.stderr);
    if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        assert!(
            default_timings.contains("linker=native-elf64"),
            "expected native-elf64 for flagless default build, got: {}",
            default_timings
        );
    }
    let default_run = Command::new(&default_bin).output_retry().unwrap();
    assert!(default_run.status.success());
    assert_eq!(String::from_utf8_lossy(&default_run.stdout).trim(), "99");

    // --dev build -> Backend::Auto -> native-elf64 on supported program
    let dev_bin = base.join("dev_bin");
    let dev_build = run_ichor(
        &base,
        &[
            "build",
            simple_src.to_str().unwrap(),
            "--dev",
            "-o",
            dev_bin.to_str().unwrap(),
            "--timings",
        ],
    );
    assert!(
        dev_build.status.success(),
        "--dev build failed: {}",
        String::from_utf8_lossy(&dev_build.stderr)
    );
    let dev_timings = String::from_utf8_lossy(&dev_build.stderr);
    if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        assert!(
            dev_timings.contains("linker=native-elf64"),
            "expected native-elf64 for --dev build on supported program, got: {}",
            dev_timings
        );
    }

    // --dev on f64 program -> falls back cleanly to Cranelift (not native-elf64)
    let dev_f64_bin = base.join("dev_f64_bin");
    let dev_f64 = run_ichor(
        &base,
        &[
            "build",
            f64_src.to_str().unwrap(),
            "--dev",
            "-o",
            dev_f64_bin.to_str().unwrap(),
            "--timings",
        ],
    );
    assert!(
        dev_f64.status.success(),
        "--dev f64 build failed: {}",
        String::from_utf8_lossy(&dev_f64.stderr)
    );
    let dev_f64_timings = String::from_utf8_lossy(&dev_f64.stderr);
    assert!(
        !dev_f64_timings.contains("linker=native-elf64"),
        "expected Cranelift fallback for f64 under --dev, got: {}",
        dev_f64_timings
    );

    // Explicit --backend=cranelift overrides --dev regardless of flag order
    for (label, args) in [
        (
            "dev_then_cranelift",
            vec![
                "build",
                simple_src.to_str().unwrap(),
                "--dev",
                "--backend=cranelift",
                "--timings",
            ],
        ),
        (
            "cranelift_then_dev",
            vec![
                "build",
                simple_src.to_str().unwrap(),
                "--backend=cranelift",
                "--dev",
                "--timings",
            ],
        ),
    ] {
        let out_bin = base.join(label);
        let mut full_args = args;
        full_args.push("-o");
        full_args.push(out_bin.to_str().unwrap());
        let res = run_ichor(&base, &full_args);
        assert!(
            res.status.success(),
            "{} failed: {}",
            label,
            String::from_utf8_lossy(&res.stderr)
        );
        let timings = String::from_utf8_lossy(&res.stderr);
        assert!(
            !timings.contains("linker=native-elf64"),
            "{} should respect explicit --backend=cranelift, got: {}",
            label,
            timings
        );
    }

    // --release preserves LLVM -O3 (not native-elf64)
    let rel_bin = base.join("rel_bin");
    let rel_build = run_ichor(
        &base,
        &[
            "build",
            simple_src.to_str().unwrap(),
            "--release",
            "-o",
            rel_bin.to_str().unwrap(),
            "--timings",
        ],
    );
    assert!(
        rel_build.status.success(),
        "--release build failed: {}",
        String::from_utf8_lossy(&rel_build.stderr)
    );
    let rel_timings = String::from_utf8_lossy(&rel_build.stderr);
    assert!(
        !rel_timings.contains("linker=native-elf64"),
        "expected LLVM backend for --release, got: {}",
        rel_timings
    );
    let rel_run = Command::new(&rel_bin).output_retry().unwrap();
    assert!(rel_run.status.success());
    assert_eq!(String::from_utf8_lossy(&rel_run.stdout).trim(), "99");

    // --opt=2 backward compatibility (does not use native-elf64)
    let opt2_bin = base.join("opt2_bin");
    let opt2_build = run_ichor(
        &base,
        &[
            "build",
            simple_src.to_str().unwrap(),
            "--opt=2",
            "-o",
            opt2_bin.to_str().unwrap(),
            "--timings",
        ],
    );
    assert!(
        opt2_build.status.success(),
        "--opt=2 build failed: {}",
        String::from_utf8_lossy(&opt2_build.stderr)
    );
    let opt2_timings = String::from_utf8_lossy(&opt2_build.stderr);
    assert!(
        !opt2_timings.contains("linker=native-elf64"),
        "expected C backend for --opt=2, got: {}",
        opt2_timings
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn native_backend_target_validation_and_auto_fallback() {
    use ichor_driver::{
        compile_source, native_host_supported, select_backend_for_target,
        validate_native_target_for_arch_os, Backend, CodegenOptions, CompileOptions, EmitKind,
    };

    let fib_rec_src = "\
fn fib(n: i64) -> i64 {
    if n <= 1 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
fn main() -> i64 {
    println_i64(fib(10));
    return 0;
}
";

    let f64_src = "\
fn main() -> i64 {
    let x: f64 = 1.5 + 2.5;
    println_f64(x);
    return 0;
}
";

    // Lower pure i64 fib_rec through the full frontend to MIR and validate target dispatch
    // for ARM64 Linux/Android and other non-x86_64 Linux targets.
    let tokens = ichor_lexer::lex(fib_rec_src).expect("lex fib_rec");
    let ast = ichor_parser::parse(&tokens).expect("parse fib_rec");
    let typed = ichor_typeck::check_program(&ast).expect("typeck fib_rec");
    let mir = ichor_mir::lower_program(&ast, &typed);

    let native_opts = CodegenOptions {
        backend: Backend::Native,
        ..CodegenOptions::default()
    };
    let auto_opts = CodegenOptions {
        backend: Backend::Auto,
        opt_level: 0,
        ..CodegenOptions::default()
    };

    for (arch, os) in [
        ("aarch64", "linux"),
        ("aarch64", "android"),
        ("x86_64", "macos"),
        ("x86_64", "windows"),
    ] {
        let target_err = validate_native_target_for_arch_os(arch, os)
            .expect_err("non-x86_64 Linux target must fail native validation");
        assert_eq!(target_err.code, "E0400");

        let dispatch_err = select_backend_for_target(&mir, &native_opts, arch, os)
            .expect_err("Backend::Native must reject unsupported target before MIR eligibility");
        assert_eq!(dispatch_err.code, "E0400");
        assert_ne!(
            dispatch_err.code, "E0410",
            "pure i64 fib_rec must never report misleading E0410 on {}-{}",
            arch, os
        );
        assert!(
            dispatch_err.message.contains("x86_64") && dispatch_err.message.contains("Linux"),
            "expected x86_64 Linux explanation, got: {}",
            dispatch_err.message
        );
        for alt in [
            "--backend=auto",
            "--backend=cranelift",
            "--backend=llvm",
            "--backend=c",
        ] {
            assert!(
                dispatch_err.message.contains(alt),
                "expected alternative `{}` in diagnostic: {}",
                alt,
                dispatch_err.message
            );
        }

        // `--backend=auto` must continue to fall back cleanly to Cranelift on ARM64 / non-x86_64 Linux
        assert_eq!(
            select_backend_for_target(&mir, &auto_opts, arch, os)
                .expect("Backend::Auto must fall back cleanly"),
            Backend::Cranelift
        );
    }

    // End-to-end driver verification on the current host target
    let base = fresh_dir("native_target_validation");
    let fib_bin = base.join("fib_rec_bin");

    if native_host_supported() {
        let res = compile_source(
            fib_rec_src,
            &CompileOptions {
                backend: Backend::Native,
                opt_level: 0,
                emit: EmitKind::Binary,
                output_path: Some(fib_bin.clone()),
                ..CompileOptions::default()
            },
        )
        .expect("pure i64 fib_rec should compile with --backend=native on x86_64 Linux");
        assert_eq!(res.backend_used, Some(Backend::Native));
        let run = Command::new(&fib_bin).output_retry().expect("run fib_rec");
        assert!(run.status.success());
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "55");

        // Genuine native-backend ABI/type eligibility failure on x86_64 Linux still reports E0410
        let f64_bin = base.join("f64_native_bin");
        let diags = compile_source(
            f64_src,
            &CompileOptions {
                backend: Backend::Native,
                opt_level: 0,
                emit: EmitKind::Binary,
                output_path: Some(f64_bin),
                ..CompileOptions::default()
            },
        )
        .expect_err("f64 program should fail native codegen on x86_64 Linux");
        assert_eq!(
            diags[0].code, "E0410",
            "expected genuine E0410 for f64 on x86_64 Linux, got: {:?}",
            diags
        );
    } else {
        let diags = compile_source(
            fib_rec_src,
            &CompileOptions {
                backend: Backend::Native,
                opt_level: 0,
                emit: EmitKind::Binary,
                output_path: Some(fib_bin.clone()),
                ..CompileOptions::default()
            },
        )
        .expect_err("Backend::Native must fail on non-x86_64 Linux host");
        assert_eq!(diags[0].code, "E0400");
        assert!(diags[0].message.contains("x86_64"));
        assert!(diags[0].message.contains("Linux"));
        assert!(!fib_bin.exists());

        let auto_res = compile_source(
            fib_rec_src,
            &CompileOptions {
                backend: Backend::Auto,
                opt_level: 0,
                emit: EmitKind::Binary,
                output_path: Some(fib_bin.clone()),
                ..CompileOptions::default()
            },
        )
        .expect("Backend::Auto must fall back cleanly on non-x86_64 Linux host");
        assert_eq!(auto_res.backend_used, Some(Backend::Cranelift));
    }

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn doc_map_show_cover_all_12_ast_items_and_cross_module_types() {
    let base = fresh_dir("inspect_all12_cli");
    fs::write(
        base.join("shared.ichor"),
        "pub struct SharedId { raw: i64 }\n",
    )
    .unwrap();
    fs::write(
        base.join("sub.ichor"),
        "pub fn sub_val() -> i64 { return 1; }\n",
    )
    .unwrap();
    let main_path = base.join("main.ichor");
    fs::write(
        &main_path,
        r#"
import shared;

/// External sub module.
mod sub;

/// Constant cap.
const CAP: i64 = 128;

/// Static flag.
static FLAG: i64 = 1;

/// Alias for shared ID.
type IdAlias = SharedId;

/// Extern C function.
extern "C" fn ext_ping(x: i64) -> i64; // SAFETY-REVIEW: test fixture for inspect ExternFn CLI test

/// Wrapper struct.
struct BoxedId {
    inner: SharedId,
}

/// Marker trait impl.
unsafe impl Send for BoxedId {}

/// Status enum.
enum Status {
    Ready,
    Done(SharedId),
}

/// Inspectable trait.
trait Inspectable {
    fn tag(self: &BoxedId) -> i64;
}

/// Trait impl block.
impl Inspectable for BoxedId {
    fn tag(self: &BoxedId) -> i64 {
        return self.inner.raw;
    }
}

/// Trace effect.
effect Trace {
    fn emit(id: SharedId);
}

/// Constructor using imported type.
fn wrap_id(id: SharedId) -> BoxedId {
    return BoxedId { inner: id };
}
"#,
    )
    .unwrap();

    // 1. `ichor map --json` includes all 12 non-import items with resolved cross-module types.
    let map_out = run_ichor(&base, &["map", main_path.to_str().unwrap(), "--json"]);
    assert!(
        map_out.status.success(),
        "ichor map failed: {}",
        String::from_utf8_lossy(&map_out.stderr)
    );
    let map_val: Value = serde_json::from_slice(&map_out.stdout).expect("valid map JSON");
    let items = map_val["modules"][0]["items"]
        .as_array()
        .expect("items array");
    for expected_kind in [
        "mod", "const", "static", "type", "extern_fn", "struct", "impl", "enum", "trait",
        "effect", "fn",
    ] {
        assert!(
            items.iter().any(|it| it["kind"].as_str() == Some(expected_kind)),
            "missing kind `{}` in map JSON: {:?}",
            expected_kind,
            items
        );
    }
    let wrap_item = items
        .iter()
        .find(|it| it["name"].as_str() == Some("wrap_id"))
        .expect("wrap_id item");
    assert_eq!(
        wrap_item["signature"].as_str(),
        Some("fn wrap_id(id: SharedId) -> BoxedId")
    );

    // 2. `ichor doc` renders all new items in markdown.
    let doc_out = run_ichor(&base, &["doc", main_path.to_str().unwrap()]);
    assert!(
        doc_out.status.success(),
        "ichor doc failed: {}",
        String::from_utf8_lossy(&doc_out.stderr)
    );
    let doc_md = String::from_utf8_lossy(&doc_out.stdout);
    for needle in [
        "const CAP: i64",
        "type IdAlias = SharedId",
        "enum Status",
        "trait Inspectable",
        "impl Inspectable for BoxedId",
        "effect Trace",
        "mod sub",
    ] {
        assert!(
            doc_md.contains(needle),
            "missing `{}` in ichor doc output",
            needle
        );
    }

    // 3. `ichor show` resolves newly supported kinds.
    let show_out = run_ichor(
        &base,
        &["show", "Trace", "--path", main_path.to_str().unwrap(), "--json"],
    );
    assert!(
        show_out.status.success(),
        "ichor show Trace failed: {}",
        String::from_utf8_lossy(&show_out.stderr)
    );
    let show_val: Value = serde_json::from_slice(&show_out.stdout).expect("valid show JSON");
    assert_eq!(show_val["matches"][0]["kind"].as_str(), Some("effect"));

    let _ = fs::remove_dir_all(&base);
}

