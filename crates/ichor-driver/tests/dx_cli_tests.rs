use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use serde_json::Value;

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
static ICHOR_BIN: OnceLock<PathBuf> = OnceLock::new();

fn fresh_dir(label: &str) -> PathBuf {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_dx_cli_test_{}_{}_{}",
        label,
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn ichor_bin() -> &'static Path {
    ICHOR_BIN
        .get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let workspace_root = manifest_dir
                .parent()
                .and_then(|p| p.parent())
                .expect("workspace root");
            let status = Command::new("cargo")
                .args(["build", "-p", "ichor-cli", "--bin", "ichor"])
                .current_dir(workspace_root)
                .status()
                .expect("build ichor binary");
            assert!(status.success(), "cargo build -p ichor-cli failed");
            let bin = workspace_root.join("target/debug/ichor");
            assert!(bin.is_file(), "expected built binary at {}", bin.display());
            bin
        })
        .as_path()
}

fn run_ichor(cwd: &Path, args: &[&str]) -> Output {
    Command::new(ichor_bin())
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("execute ichor")
}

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
    assert_eq!(list_val["version"].as_str(), Some("0.1.0"));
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
