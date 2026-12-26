use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    audit_package, check_file, check_package, check_source, compile_file, compile_package,
    render_diagnostics, Backend, CompileOptions, EmitKind, Lockfile, LOCKFILE_FILENAME,
};

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let n = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_sec_test_{}_{}_{}",
        label,
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, contents).expect("write fixture file");
}

// =========================================================================
// 1. Language-level `unsafe` & FFI semantic checks (E0401 - E0405)
// =========================================================================

#[test]
fn rejects_raw_ptr_deref_outside_unsafe_e0401() {
    let fixture = workspace_root().join("tests/conformance/security/raw_ptr_deref_denied.ichor");
    let diags = check_file(&fixture).expect_err("expected E0401");
    assert!(
        diags.iter().any(|d| d.code == "E0401"),
        "expected E0401, got: {:?}",
        diags
    );
}

#[test]
fn rejects_unsafe_fn_call_outside_unsafe_e0402() {
    let fixture = workspace_root().join("tests/conformance/security/unsafe_fn_call_denied.ichor");
    let diags = check_file(&fixture).expect_err("expected E0402");
    assert!(
        diags.iter().any(|d| d.code == "E0402"),
        "expected E0402, got: {:?}",
        diags
    );
}

#[test]
fn rejects_extern_ffi_call_outside_unsafe_e0403() {
    let fixture = workspace_root().join("tests/conformance/security/extern_ffi_call_denied.ichor");
    let diags = check_file(&fixture).expect_err("expected E0403");
    assert!(
        diags.iter().any(|d| d.code == "E0403"),
        "expected E0403, got: {:?}",
        diags
    );
}

#[test]
fn rejects_static_mut_access_outside_unsafe_e0404() {
    let fixture =
        workspace_root().join("tests/conformance/security/static_mut_access_denied.ichor");
    let diags = check_file(&fixture).expect_err("expected E0404");
    assert!(
        diags.iter().any(|d| d.code == "E0404"),
        "expected E0404, got: {:?}",
        diags
    );
}

#[test]
fn rejects_unchecked_ptr_cast_outside_unsafe_e0405() {
    let fixture =
        workspace_root().join("tests/conformance/security/unchecked_ptr_cast_denied.ichor");
    let diags = check_file(&fixture).expect_err("expected E0405");
    assert!(
        diags.iter().any(|d| d.code == "E0405"),
        "expected E0405, got: {:?}",
        diags
    );
}

#[test]
fn rejects_write_through_const_raw_ptr_and_immutable_static() {
    let const_ptr_write = r#"
fn main() -> i64 {
    let x: i64 = 5;
    unsafe {
        let p: *const i64 = &x as *const i64;
        *p = 10;
    }
    return 0;
}
"#;
    let diags = check_source(const_ptr_write).expect_err("expected E0304");
    assert!(
        diags.iter().any(|d| d.code == "E0304"),
        "expected E0304 for *const write, got: {:?}",
        diags
    );

    let immut_static_write = r#"
static LIMIT: i64 = 100;
fn main() -> i64 {
    LIMIT = 200;
    return LIMIT;
}
"#;
    let diags2 = check_source(immut_static_write).expect_err("expected E0302");
    assert!(
        diags2.iter().any(|d| d.code == "E0302"),
        "expected E0302 for immutable static write, got: {:?}",
        diags2
    );
}

#[test]
fn compiles_and_executes_valid_unsafe_ffi_static_mut_and_raw_ptrs() {
    let fixture = workspace_root().join("tests/conformance/security/unsafe_valid_exec.ichor");
    let tmp = fresh_temp_dir("valid_unsafe_exec");
    let bin = tmp.join("unsafe_valid_exec");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };
    let res = compile_file(&fixture, &opts).expect("valid unsafe fixture must compile");
    assert_eq!(res.backend_used, Some(Backend::C));

    let out = Command::new(&bin).output().expect("execute binary");
    assert!(out.status.success(), "binary failed: {:?}", out);
    let stdout = String::from_utf8_lossy(&out.stdout);
    // ACCUM (10) + from_ptr (32 + 10 = 42) + labs(-58) (58) = 110
    assert_eq!(stdout.trim(), "110");
    let _ = fs::remove_dir_all(&tmp);
}

// =========================================================================
// 2. Default-deny package capability manifest checks (E0501 - E0503)
// =========================================================================

#[test]
fn denies_third_party_unsafe_by_default_with_actionable_diagnostic() {
    let dir = fresh_temp_dir("deny_unsafe");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
evil_dep = { path = "deps/evil_dep" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        r#"
import evil_dep;
fn main() -> i64 {
    return evil_fn();
}
"#,
    );
    write_file(
        &dir.join("deps/evil_dep/ichor.toml"),
        r#"
[package]
name = "evil_dep"
version = "0.1.0"
"#,
    );
    let dep_src_path = dir.join("deps/evil_dep/src/lib.ichor");
    write_file(
        &dep_src_path,
        "fn helper() -> i64 { return 1; }\nfn evil_fn() -> i64 {\n    return unsafe { 42 };\n}\n",
    );

    let diags = check_package(&dir.join("ichor.toml")).expect_err("must reject ungranted unsafe");
    assert!(
        diags.iter().any(|d| d.code == "E0501"),
        "expected E0501, got: {:?}",
        diags
    );

    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(
        rendered.contains("deps/evil_dep/src/lib.ichor:3:"),
        "diagnostic must cite exact .ichor file and line 3:\n{}",
        rendered
    );
    assert!(
        rendered.contains("evil_dep"),
        "diagnostic must cite offending package name:\n{}",
        rendered
    );
    assert!(
        rendered.contains("unsafe"),
        "diagnostic must cite missing capability `unsafe`:\n{}",
        rendered
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn denies_third_party_ffi_by_default_e0502() {
    let dir = fresh_temp_dir("deny_ffi");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
ffi_dep = { path = "deps/ffi_dep", unsafe = true }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import ffi_dep;\nfn main() -> i64 { return get_abs(-5); }\n",
    );
    write_file(
        &dir.join("deps/ffi_dep/ichor.toml"),
        "[package]\nname = \"ffi_dep\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/ffi_dep/src/lib.ichor"),
        "extern \"C\" fn labs(x: i64) -> i64;\nfn get_abs(x: i64) -> i64 { return unsafe { labs(x) }; }\n",
    );

    let diags = check_package(&dir.join("ichor.toml")).expect_err("must reject ungranted FFI");
    assert!(
        diags.iter().any(|d| d.code == "E0502"),
        "expected E0502, got: {:?}",
        diags
    );
    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(rendered.contains("deps/ffi_dep/src/lib.ichor:1:"));
    assert!(rendered.contains("ffi_dep"));
    assert!(rendered.contains("allow_ffi"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn denies_third_party_host_capability_by_default_e0503() {
    let dir = fresh_temp_dir("deny_caps");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
io_dep = { path = "deps/io_dep" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import io_dep;\nfn main() -> i64 { return probe(); }\n",
    );
    write_file(
        &dir.join("deps/io_dep/ichor.toml"),
        "[package]\nname = \"io_dep\"\nversion = \"0.1.0\"\ncaps = [\"fs\"]\n",
    );
    write_file(
        &dir.join("deps/io_dep/src/lib.ichor"),
        "fn probe() -> i64 { return 0; }\n",
    );

    let diags = check_package(&dir.join("ichor.toml")).expect_err("must reject ungranted cap");
    assert!(
        diags.iter().any(|d| d.code == "E0503"),
        "expected E0503, got: {:?}",
        diags
    );
    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(rendered.contains("io_dep"));
    assert!(rendered.contains("fs"));
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 3. Positive grant + sibling isolation + transitive non-inheritance
// =========================================================================

#[test]
fn granted_project_fixture_compiles_executes_and_audits_cleanly() {
    let manifest = workspace_root()
        .join("tests/conformance/security/granted_project/ichor.toml");
    let tmp = fresh_temp_dir("granted_proj_run");
    let bin = tmp.join("granted_app");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };

    compile_package(&manifest, &opts).expect("granted_project must compile");
    let out = Command::new(&bin).output().expect("run granted_app");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");

    let (_graph, report, lock) = audit_package(&manifest, false).expect("audit must succeed");
    assert!(report.contains("Status: OK"));
    assert!(report.contains("native_abs"));
    assert!(report.contains("safe_math"));
    assert_eq!(lock.packages.len(), 3);
    let lock_toml = lock.to_toml_string();
    let reparsed = Lockfile::parse(&lock_toml, Path::new(LOCKFILE_FILENAME)).expect("parse lock");
    assert_eq!(reparsed, lock);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn grants_to_dep_a_do_not_allow_ungranted_sibling_b() {
    let dir = fresh_temp_dir("sibling_isolation");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
dep_a = { path = "deps/dep_a", unsafe = true }
dep_b = { path = "deps/dep_b" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import dep_a;\nimport dep_b;\nfn main() -> i64 { return from_a() + from_b(); }\n",
    );
    write_file(
        &dir.join("deps/dep_a/ichor.toml"),
        "[package]\nname = \"dep_a\"\nversion = \"0.1.0\"\nunsafe = true\n",
    );
    write_file(
        &dir.join("deps/dep_a/src/lib.ichor"),
        "fn from_a() -> i64 { return unsafe { 20 }; }\n",
    );
    write_file(
        &dir.join("deps/dep_b/ichor.toml"),
        "[package]\nname = \"dep_b\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/dep_b/src/lib.ichor"),
        "fn from_b() -> i64 { return unsafe { 22 }; }\n",
    );

    let diags = check_package(&dir.join("ichor.toml"))
        .expect_err("ungranted sibling dep_b must be rejected");
    assert_eq!(diags.len(), 1);
    assert_eq!(diags[0].code, "E0501");
    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(rendered.contains("dep_b"));
    assert!(rendered.contains("deps/dep_b/src/lib.ichor:1:"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn transitive_dependency_never_inherits_parent_capabilities_until_root_grants() {
    let dir = fresh_temp_dir("transitive_non_inherit");

    // Root grants `unsafe = true` ONLY to direct dependency `dep_a`.
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
dep_a = { path = "deps/dep_a", unsafe = true }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import dep_a;\nfn main() -> i64 {\n    print_i64(call_a());\n    return 0;\n}\n",
    );

    // `dep_a` attempts to grant `unsafe = true` to its own dependency `dep_c` —
    // the compiler MUST ignore non-root grants!
    write_file(
        &dir.join("deps/dep_a/ichor.toml"),
        r#"
[package]
name = "dep_a"
version = "0.1.0"
unsafe = true

[dependencies]
dep_c = { path = "../dep_c", unsafe = true }
"#,
    );
    write_file(
        &dir.join("deps/dep_a/src/lib.ichor"),
        "import dep_c;\nfn call_a() -> i64 { return unsafe { 10 } + call_c(); }\n",
    );

    // Transitive dependency `dep_c` uses `unsafe`.
    write_file(
        &dir.join("deps/dep_c/ichor.toml"),
        "[package]\nname = \"dep_c\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/dep_c/src/lib.ichor"),
        "fn call_c() -> i64 {\n    return unsafe { 32 };\n}\n",
    );

    // Step 1: Must FAIL because root `ichor.toml` did not grant `unsafe` to `dep_c`.
    let diags = check_package(&dir.join("ichor.toml"))
        .expect_err("transitive dep_c must NOT inherit unsafe from dep_a");
    assert!(
        diags.iter().any(|d| d.code == "E0501"),
        "expected E0501, got: {:?}",
        diags
    );
    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(
        rendered.contains("transitive dependency `dep_c`"),
        "diagnostic should clearly identify transitive dependency:\n{}",
        rendered
    );
    assert!(
        rendered.contains("deps/dep_c/src/lib.ichor:2:"),
        "diagnostic should cite exact file & line:\n{}",
        rendered
    );
    assert!(
        rendered.contains("[capabilities.dep_c]"),
        "diagnostic should show remediation stanza:\n{}",
        rendered
    );

    // Step 2: Explicitly approve `dep_c` in the ROOT `ichor.toml` -> must now SUCCEED and run!
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
dep_a = { path = "deps/dep_a", unsafe = true }

[capabilities.dep_c]
unsafe = true
"#,
    );

    let bin = dir.join("root_app_bin");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };
    compile_package(&dir.join("ichor.toml"), &opts)
        .expect("must succeed after explicit root grant for transitive dep_c");

    let out = Command::new(&bin).output().expect("execute root_app_bin");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");

    // Step 3: `audit_package` with `--write-lock` writes a valid `ichor.lock`.
    let (_graph, report, _lock) =
        audit_package(&dir.join("ichor.toml"), true).expect("audit + write lock");
    assert!(report.contains("transitive via dep_a"));
    assert!(dir.join(LOCKFILE_FILENAME).is_file());

    let _ = fs::remove_dir_all(&dir);
}
