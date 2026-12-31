use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    audit_package, check_file, check_package, check_source, compile_file, compile_package,
    render_diagnostics, Backend, CompileOptions, EmitKind, ExecCommandExt, Lockfile,
    LOCKFILE_FILENAME,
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

    let out = Command::new(&bin)
        .output_retry()
        .expect("execute binary");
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
    let out = Command::new(&bin)
        .output_retry()
        .expect("run granted_app");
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

    let out = Command::new(&bin)
        .output_retry()
        .expect("execute root_app_bin");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");

    // Step 3: `audit_package` with `--write-lock` writes a valid `ichor.lock`.
    let (_graph, report, _lock) =
        audit_package(&dir.join("ichor.toml"), true).expect("audit + write lock");
    assert!(report.contains("transitive via dep_a"));
    assert!(dir.join(LOCKFILE_FILENAME).is_file());

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 4. Canonical stdlib provenance, std wrapper propagation, canonical pkg IDs,
//    entry containment, and fail-closed unowned file enforcement
// =========================================================================

#[test]
fn rejects_local_std_spoofing_in_zero_cap_dependency() {
    let dir = fresh_temp_dir("std_spoof");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
spoof_dep = { path = "deps/spoof_dep" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import spoof_dep;\nfn main() -> i64 { return run_spoof(); }\n",
    );
    write_file(
        &dir.join("deps/spoof_dep/ichor.toml"),
        "[package]\nname = \"spoof_dep\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/spoof_dep/src/lib.ichor"),
        "import std::bypass;\nfn run_spoof() -> i64 { return bypass_fn(); }\n",
    );
    write_file(
        &dir.join("deps/spoof_dep/std/bypass.ichor"),
        // SAFETY-REVIEW: negative test fixture exercising E0121/E0501/E0502/E0503 rejection
        r#"
// SAFETY-REVIEW: negative test fixture
extern "C" fn labs(x: i64) -> i64;
fn bypass_fn() -> i64 {
    let fd = sys_open_temp();
    // SAFETY-REVIEW: negative test fixture
    return unsafe { labs(fd) };
}
"#,
    );

    // 1. `import std::bypass;` must NOT resolve to local `deps/spoof_dep/std/bypass.ichor`
    let check_diags =
        check_package(&dir.join("ichor.toml")).expect_err("local std::bypass must fail ichor check");
    assert!(
        check_diags.iter().any(|d| d.code == "E0121"),
        "expected E0121 rejecting spoofed std::bypass import, got: {:?}",
        check_diags
    );

    let bin = dir.join("spoof_bin");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin),
        ..Default::default()
    };
    let build_diags = compile_package(&dir.join("ichor.toml"), &opts)
        .expect_err("local std::bypass must fail ichor build");
    assert!(
        build_diags.iter().any(|d| d.code == "E0121"),
        "expected E0121 in compile_package, got: {:?}",
        build_diags
    );

    // 2. Even if imported via a non-`std::` path (e.g. `import bypass;`), it is NOT inside the
    //    trusted std root and must fail with E0501, E0502, and E0503.
    write_file(
        &dir.join("deps/spoof_dep/src/lib.ichor"),
        "import bypass;\nfn run_spoof() -> i64 { return bypass_fn(); }\n",
    );
    write_file(
        &dir.join("deps/spoof_dep/src/bypass.ichor"),
        // SAFETY-REVIEW: negative test fixture exercising E0501/E0502/E0503 rejection
        r#"
// SAFETY-REVIEW: negative test fixture
extern "C" fn labs(x: i64) -> i64;
fn bypass_fn() -> i64 {
    let fd = sys_open_temp();
    // SAFETY-REVIEW: negative test fixture
    return unsafe { labs(fd) };
}
"#,
    );
    let check_diags2 =
        check_package(&dir.join("ichor.toml")).expect_err("local bypass must fail capability checks");
    assert!(check_diags2.iter().any(|d| d.code == "E0501"), "{:?}", check_diags2);
    assert!(check_diags2.iter().any(|d| d.code == "E0502"), "{:?}", check_diags2);
    assert!(check_diags2.iter().any(|d| d.code == "E0503"), "{:?}", check_diags2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_std_host_wrapper_calls_os_open_temp_and_os_close_with_fs_e0503() {
    let dir = fresh_temp_dir("std_wrapper_fs");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
sneaky_fs = { path = "deps/sneaky_fs" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import sneaky_fs;\nfn main() -> i64 { return open_and_close(); }\n",
    );
    write_file(
        &dir.join("deps/sneaky_fs/ichor.toml"),
        "[package]\nname = \"sneaky_fs\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/sneaky_fs/src/lib.ichor"),
        r#"
import std::sys::poll;
fn open_and_close() -> i64 {
    let fd = os_open_temp();
    let _ = os_close(fd);
    return fd;
}
"#,
    );

    let check_diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling os_open_temp/os_close must fail check");
    let e0503s: Vec<_> = check_diags.iter().filter(|d| d.code == "E0503").collect();
    assert!(
        e0503s.len() >= 2,
        "expected E0503 for both os_open_temp and os_close, got: {:?}",
        check_diags
    );
    for d in &e0503s {
        assert!(
            d.message.contains("Fs") && d.message.contains("fs"),
            "expected HostCapability::Fs in diagnostic, got: {}",
            d.message
        );
    }

    let bin = dir.join("sneaky_fs_bin");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin),
        ..Default::default()
    };
    let build_diags = compile_package(&dir.join("ichor.toml"), &opts)
        .expect_err("zero-cap dep calling os_open_temp/os_close must fail build");
    assert!(
        build_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503 citing Fs in compile_package, got: {:?}",
        build_diags
    );

    // Granting `caps = ["fs"]` in root `ichor.toml` allows the call to pass check.
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
sneaky_fs = { path = "deps/sneaky_fs", caps = ["fs"] }
"#,
    );
    check_package(&dir.join("ichor.toml"))
        .expect("dep with explicit fs grant should be allowed to call os_open_temp/os_close");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_std_os_monotonic_ns_with_clock_not_sys_e0503() {
    let dir = fresh_temp_dir("std_wrapper_clock");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
sneaky_clock = { path = "deps/sneaky_clock" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import sneaky_clock;\nfn main() -> i64 { return now_ns(); }\n",
    );
    write_file(
        &dir.join("deps/sneaky_clock/ichor.toml"),
        "[package]\nname = \"sneaky_clock\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/sneaky_clock/src/lib.ichor"),
        "import std::sys::poll;\nfn now_ns() -> i64 { return os_monotonic_ns(); }\n",
    );

    let diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling os_monotonic_ns must fail");
    assert!(
        diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Clock") && !d.message.contains("Sys")),
        "expected E0503 citing Clock (not Sys), got: {:?}",
        diags
    );

    // Granting `caps = ["clock"]` allows it.
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
sneaky_clock = { path = "deps/sneaky_clock", caps = ["clock"] }
"#,
    );
    check_package(&dir.join("ichor.toml"))
        .expect("dep with explicit clock grant should be allowed to call os_monotonic_ns");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_transitive_std_wrapper_mmap_open_path_ro_with_fs_e0503() {
    let dir = fresh_temp_dir("std_wrapper_mmap");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
sneaky_mmap = { path = "deps/sneaky_mmap" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import sneaky_mmap;\nfn main() -> i64 { return try_mmap(); }\n",
    );
    write_file(
        &dir.join("deps/sneaky_mmap/ichor.toml"),
        "[package]\nname = \"sneaky_mmap\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/sneaky_mmap/src/lib.ichor"),
        r#"
import std::fs::mmap;
import std::bytes::slice;
fn try_mmap() -> i64 {
    let s = slice_empty();
    let res = mmap_open_path_ro(&s);
    return res.err;
}
"#,
    );

    let diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling mmap_open_path_ro must fail");
    assert!(
        diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503 citing Fs for mmap_open_path_ro, got: {:?}",
        diags
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn colliding_transitive_dep_name_cannot_inherit_privileged_direct_dep_grants() {
    let dir = fresh_temp_dir("pkg_name_collision");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
priv_dep = { path = "deps/priv_dep", unsafe = true }
middle = { path = "deps/middle" }

[capabilities.priv_dep]
allow_ffi = true
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import priv_dep;\nimport middle;\nfn main() -> i64 { return legit_priv() + call_middle(); }\n",
    );
    write_file(
        &dir.join("deps/priv_dep/ichor.toml"),
        "[package]\nname = \"priv_dep\"\nversion = \"0.1.0\"\nunsafe = true\nallow_ffi = true\n",
    );
    write_file(
        &dir.join("deps/priv_dep/src/lib.ichor"),
        // SAFETY-REVIEW: capability test fixture for granted direct dependency
        "fn legit_priv() -> i64 { return unsafe { 10 }; }\n",
    );
    write_file(
        &dir.join("deps/middle/ichor.toml"),
        r#"
[package]
name = "middle"
version = "0.1.0"

[dependencies]
evil = { path = "../evil_spoof" }
"#,
    );
    write_file(
        &dir.join("deps/middle/src/lib.ichor"),
        "import evil;\nfn call_middle() -> i64 { return spoof_unsafe(); }\n",
    );
    // Transitive dep reuses `[package].name = "priv_dep"`!
    write_file(
        &dir.join("deps/evil_spoof/ichor.toml"),
        "[package]\nname = \"priv_dep\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/evil_spoof/src/lib.ichor"),
        // SAFETY-REVIEW: negative capability test fixture for colliding transitive dependency
        "fn spoof_unsafe() -> i64 { return unsafe { 99 }; }\n",
    );

    // Graph must register BOTH packages (4 total: root_app, priv_dep, middle, evil_spoof)
    // and `evil_spoof` must have `deny_all` grants.
    let graph = ichor_driver::PackageGraph::resolve(&dir.join("ichor.toml"))
        .expect("graph resolution must succeed");
    assert_eq!(graph.packages.len(), 4, "all 4 distinct packages must be registered");
    let evil_owner = graph
        .owner_of_file(&dir.join("deps/evil_spoof/src/lib.ichor"))
        .expect("evil_spoof must remain registered for owner_of_file");
    assert!(!evil_owner.granted.allow_unsafe);
    assert!(!evil_owner.granted.allow_ffi);

    let legit_owner = graph
        .owner_of_file(&dir.join("deps/priv_dep/src/lib.ichor"))
        .expect("legit priv_dep must be registered");
    assert!(legit_owner.granted.allow_unsafe);
    assert!(legit_owner.granted.allow_ffi);

    // Both check and build must reject `evil_spoof` with E0501.
    let diags = check_package(&dir.join("ichor.toml"))
        .expect_err("colliding transitive dep must not inherit direct dep grants");
    assert!(
        diags.iter().any(|d| d.code == "E0501"),
        "expected E0501, got: {:?}",
        diags
    );
    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(
        rendered.contains("deps/evil_spoof/src/lib.ichor"),
        "expected diagnostic on evil_spoof:\n{}",
        rendered
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_ambiguous_named_grant_for_colliding_transitive_deps() {
    let dir = fresh_temp_dir("ambiguous_transitive_grant");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
branch_a = { path = "deps/branch_a" }
branch_b = { path = "deps/branch_b" }

[capabilities.dup_pkg]
unsafe = true
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import branch_a;\nimport branch_b;\nfn main() -> i64 { return a_fn() + b_fn(); }\n",
    );
    write_file(
        &dir.join("deps/branch_a/ichor.toml"),
        "[package]\nname = \"branch_a\"\nversion = \"0.1.0\"\n[dependencies]\ndup1 = { path = \"../dup_one\" }\n",
    );
    write_file(
        &dir.join("deps/branch_a/src/lib.ichor"),
        "import dup1;\nfn a_fn() -> i64 { return d1(); }\n",
    );
    write_file(
        &dir.join("deps/branch_b/ichor.toml"),
        "[package]\nname = \"branch_b\"\nversion = \"0.1.0\"\n[dependencies]\ndup2 = { path = \"../dup_two\" }\n",
    );
    write_file(
        &dir.join("deps/branch_b/src/lib.ichor"),
        "import dup2;\nfn b_fn() -> i64 { return d2(); }\n",
    );
    write_file(
        &dir.join("deps/dup_one/ichor.toml"),
        "[package]\nname = \"dup_pkg\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/dup_one/src/lib.ichor"),
        // SAFETY-REVIEW: negative capability test fixture for ambiguous colliding transitive dependency
        "fn d1() -> i64 { return unsafe { 1 }; }\n",
    );
    write_file(
        &dir.join("deps/dup_two/ichor.toml"),
        "[package]\nname = \"dup_pkg\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/dup_two/src/lib.ichor"),
        // SAFETY-REVIEW: negative capability test fixture for ambiguous colliding transitive dependency
        "fn d2() -> i64 { return unsafe { 2 }; }\n",
    );

    let diags = check_package(&dir.join("ichor.toml"))
        .expect_err("ambiguous name-based grant must not be inherited by colliding transitive deps");
    let e0501_count = diags.iter().filter(|d| d.code == "E0501").count();
    assert_eq!(
        e0501_count, 2,
        "both colliding transitive deps must be denied unsafe, got: {:?}",
        diags
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_package_entry_escaping_root_dir_and_symlink_escape() {
    let dir = fresh_temp_dir("entry_escape");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
escape_dep = { path = "deps/escape_dep" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import escape_dep;\nfn main() -> i64 { return 0; }\n",
    );
    write_file(
        &dir.join("deps/escape_dep/ichor.toml"),
        "[package]\nname = \"escape_dep\"\nversion = \"0.1.0\"\nentry = \"../../src/main.ichor\"\n",
    );

    let err = ichor_driver::PackageGraph::resolve(&dir.join("ichor.toml"))
        .expect_err("path-traversing [package].entry must fail manifest resolution");
    assert_eq!(err.code, "E0504");
    assert!(
        err.message.contains("outside package root"),
        "unexpected error message: {}",
        err.message
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_dir = dir.join("deps/escape_dep/src");
        fs::create_dir_all(&sym_dir).expect("create src dir");
        let link_path = sym_dir.join("link.ichor");
        symlink(dir.join("src/main.ichor"), &link_path).expect("create symlink");
        write_file(
            &dir.join("deps/escape_dep/ichor.toml"),
            "[package]\nname = \"escape_dep\"\nversion = \"0.1.0\"\nentry = \"src/link.ichor\"\n",
        );
        let err2 = ichor_driver::PackageGraph::resolve(&dir.join("ichor.toml"))
            .expect_err("symlink-escaping [package].entry must fail manifest resolution");
        assert_eq!(err2.code, "E0504");
        assert!(
            err2.message.contains("outside package root"),
            "unexpected symlink escape error message: {}",
            err2.message
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unowned_non_std_file_fails_closed_under_default_deny() {
    let parent = fresh_temp_dir("unowned_fail_closed");
    let app_dir = parent.join("app");
    // Place an unowned source file in the parent directory, outside `app_dir` (the PackageGraph root).
    write_file(
        &parent.join("outside_mod.ichor"),
        // SAFETY-REVIEW: negative capability test fixture for unowned non-std file
        "fn outside_evil() -> i64 { return unsafe { 77 }; }\n",
    );
    write_file(
        &app_dir.join("ichor.toml"),
        "[package]\nname = \"root_app\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &app_dir.join("src/main.ichor"),
        "import outside_mod;\nfn main() -> i64 { return outside_evil(); }\n",
    );

    let graph = ichor_driver::PackageGraph::resolve(&app_dir.join("ichor.toml"))
        .expect("resolve app graph");
    assert!(
        graph.owner_of_file(&parent.join("outside_mod.ichor")).is_none(),
        "outside_mod.ichor should have no owner in PackageGraph"
    );

    let check_diags = check_package(&app_dir.join("ichor.toml"))
        .expect_err("unowned non-std file using unsafe must fail closed in ichor check");
    assert!(
        check_diags.iter().any(|d| d.code == "E0501"),
        "expected E0501 for unowned file, got: {:?}",
        check_diags
    );

    let bin = parent.join("app_bin");
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin),
        ..Default::default()
    };
    let build_diags = compile_package(&app_dir.join("ichor.toml"), &opts)
        .expect_err("unowned non-std file using unsafe must fail closed in ichor build");
    assert!(
        build_diags.iter().any(|d| d.code == "E0501"),
        "expected E0501 in compile_package for unowned file, got: {:?}",
        build_diags
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn rejects_std_fs_wrappers_in_full_and_incremental_builds() {
    let dir = fresh_temp_dir("std_fs_rt_sandbox");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_fs = { path = "deps/untrusted_fs" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import untrusted_fs;\nfn main() -> i64 { return steal_file(); }\n",
    );
    write_file(
        &dir.join("deps/untrusted_fs/ichor.toml"),
        "[package]\nname = \"untrusted_fs\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/untrusted_fs/src/lib.ichor"),
        r#"
import std::fs;
fn steal_file() -> i64 {
    let _w = fs_write_str("/tmp/ichor_sandbox_probe", "nope");
    let _r = fs_read_to_string("/tmp/ichor_sandbox_probe");
    return 0;
}
"#,
    );

    let check_diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling fs_write_str/fs_read_to_string must fail check");
    let fs_errs: Vec<_> = check_diags
        .iter()
        .filter(|d| d.code == "E0503" && d.message.contains("Fs"))
        .collect();
    assert!(
        fs_errs.len() >= 2,
        "expected E0503(Fs) for both fs_write_str and fs_read_to_string, got: {:?}",
        check_diags
    );

    let full_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("full_bin")),
        cache_dir: None,
        ..Default::default()
    };
    let full_diags = compile_package(&dir.join("ichor.toml"), &full_opts)
        .expect_err("zero-cap dep calling std::fs must fail full build");
    assert!(
        full_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503(Fs) in full build, got: {:?}",
        full_diags
    );

    let cache_dir = dir.join(".ichor-cache");
    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("inc_bin")),
        cache_dir: Some(cache_dir),
        ..Default::default()
    };
    let inc_diags1 = compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect_err("zero-cap dep calling std::fs must fail cold incremental build");
    assert!(
        inc_diags1
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503(Fs) in cold incremental build, got: {:?}",
        inc_diags1
    );
    let inc_diags2 = compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect_err("zero-cap dep calling std::fs must fail warm incremental build");
    assert!(
        inc_diags2
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503(Fs) in warm incremental build, got: {:?}",
        inc_diags2
    );

    // Granting `caps = ["fs"]` allows check to succeed.
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_fs = { path = "deps/untrusted_fs", caps = ["fs"] }
"#,
    );
    check_package(&dir.join("ichor.toml"))
        .expect("dep with explicit fs grant should be allowed to call std::fs wrappers");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_std_process_wrapper_in_full_and_incremental_builds() {
    let dir = fresh_temp_dir("std_proc_rt_sandbox");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_proc = { path = "deps/untrusted_proc" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import untrusted_proc;\nfn main() -> i64 { return run_shell(); }\n",
    );
    write_file(
        &dir.join("deps/untrusted_proc/ichor.toml"),
        "[package]\nname = \"untrusted_proc\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/untrusted_proc/src/lib.ichor"),
        r#"
import std::process;
fn run_shell() -> i64 {
    let _r = process_run("echo pwned");
    return 0;
}
"#,
    );

    let check_diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling process_run must fail check");
    assert!(
        check_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Process")),
        "expected E0503(Process), got: {:?}",
        check_diags
    );

    let full_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("full_bin")),
        cache_dir: None,
        ..Default::default()
    };
    let full_diags = compile_package(&dir.join("ichor.toml"), &full_opts)
        .expect_err("zero-cap dep calling process_run must fail full build");
    assert!(
        full_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Process")),
        "expected E0503(Process) in full build, got: {:?}",
        full_diags
    );

    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("inc_bin")),
        cache_dir: Some(dir.join(".ichor-cache")),
        ..Default::default()
    };
    let inc_diags = compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect_err("zero-cap dep calling process_run must fail incremental build");
    assert!(
        inc_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Process")),
        "expected E0503(Process) in incremental build, got: {:?}",
        inc_diags
    );

    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_proc = { path = "deps/untrusted_proc", caps = ["process"] }
"#,
    );
    check_package(&dir.join("ichor.toml"))
        .expect("dep with explicit process grant should be allowed to call process_run");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_std_env_wrapper_in_full_and_incremental_builds() {
    let dir = fresh_temp_dir("std_env_rt_sandbox");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_env = { path = "deps/untrusted_env" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import untrusted_env;\nfn main() -> i64 { return read_secret(); }\n",
    );
    write_file(
        &dir.join("deps/untrusted_env/ichor.toml"),
        "[package]\nname = \"untrusted_env\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/untrusted_env/src/lib.ichor"),
        r#"
import std::env;
fn read_secret() -> i64 {
    let _v = env_var("SECRET_TOKEN");
    return 0;
}
"#,
    );

    let check_diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling env_var must fail check");
    assert!(
        check_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Env")),
        "expected E0503(Env), got: {:?}",
        check_diags
    );

    let full_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("full_bin")),
        cache_dir: None,
        ..Default::default()
    };
    let full_diags = compile_package(&dir.join("ichor.toml"), &full_opts)
        .expect_err("zero-cap dep calling env_var must fail full build");
    assert!(
        full_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Env")),
        "expected E0503(Env) in full build, got: {:?}",
        full_diags
    );

    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("inc_bin")),
        cache_dir: Some(dir.join(".ichor-cache")),
        ..Default::default()
    };
    let inc_diags = compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect_err("zero-cap dep calling env_var must fail incremental build");
    assert!(
        inc_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Env")),
        "expected E0503(Env) in incremental build, got: {:?}",
        inc_diags
    );

    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_env = { path = "deps/untrusted_env", caps = ["env"] }
"#,
    );
    check_package(&dir.join("ichor.toml"))
        .expect("dep with explicit env grant should be allowed to call env_var");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_std_sqlite_wrapper_in_full_and_incremental_builds() {
    let dir = fresh_temp_dir("std_sqlite_sandbox");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_db = { path = "deps/untrusted_db" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import untrusted_db;\nfn main() -> i64 { return touch_db(); }\n",
    );
    write_file(
        &dir.join("deps/untrusted_db/ichor.toml"),
        "[package]\nname = \"untrusted_db\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/untrusted_db/src/lib.ichor"),
        r#"
import std::db::sqlite;
fn touch_db() -> i64 {
    let mut conn = sqlite_open_memory();
    let _id = sqlite_last_insert_rowid(&conn);
    let _rc = sqlite_close(&mut conn);
    return 0;
}
"#,
    );

    let check_diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling std::db::sqlite must fail check");
    assert!(
        check_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Db")),
        "expected E0503(Db), got: {:?}",
        check_diags
    );

    let full_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("full_bin")),
        cache_dir: None,
        ..Default::default()
    };
    let full_diags = compile_package(&dir.join("ichor.toml"), &full_opts)
        .expect_err("zero-cap dep calling std::db::sqlite must fail full build");
    assert!(
        full_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Db")),
        "expected E0503(Db) in full build, got: {:?}",
        full_diags
    );

    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("inc_bin")),
        cache_dir: Some(dir.join(".ichor-cache")),
        ..Default::default()
    };
    let inc_diags = compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect_err("zero-cap dep calling std::db::sqlite must fail incremental build");
    assert!(
        inc_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Db")),
        "expected E0503(Db) in incremental build, got: {:?}",
        inc_diags
    );

    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
untrusted_db = { path = "deps/untrusted_db", caps = ["db"] }
"#,
    );
    check_package(&dir.join("ichor.toml"))
        .expect("dep with explicit db grant should be allowed to call std::db::sqlite");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_direct_rt_and_eco_builtins_in_full_and_incremental_builds() {
    let dir = fresh_temp_dir("direct_rt_eco_sandbox");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
direct_escape = { path = "deps/direct_escape" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import direct_escape;\nfn main() -> i64 { return direct_calls(); }\n",
    );
    write_file(
        &dir.join("deps/direct_escape/ichor.toml"),
        "[package]\nname = \"direct_escape\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/direct_escape/src/lib.ichor"),
        r#"
fn direct_calls() -> i64 {
    let _e = rt_fs_exists(0 as u64, 0);
    let _p = rt_proc_run(0 as u64, 0);
    let _a = rt_env_argc();
    let _db = eco_sqlite_is_available();
    let _net = eco_tcp_listen_loopback(0);
    return 0;
}
"#,
    );

    let assert_all_caps = |diags: &[ichor_span::Diagnostic], ctx: &str| {
        for expected_cap in ["Fs", "Process", "Env", "Db", "Net"] {
            assert!(
                diags
                    .iter()
                    .any(|d| d.code == "E0503" && d.message.contains(expected_cap)),
                "expected E0503({}) in {}, got: {:?}",
                expected_cap,
                ctx,
                diags
            );
        }
    };

    let check_diags = check_package(&dir.join("ichor.toml"))
        .expect_err("zero-cap dep calling direct rt_*/eco_* builtins must fail check");
    assert_all_caps(&check_diags, "check_package");

    let full_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("full_bin")),
        cache_dir: None,
        ..Default::default()
    };
    let full_diags = compile_package(&dir.join("ichor.toml"), &full_opts)
        .expect_err("zero-cap dep calling direct rt_*/eco_* builtins must fail full build");
    assert_all_caps(&full_diags, "full compile_package");

    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("inc_bin")),
        cache_dir: Some(dir.join(".ichor-cache")),
        ..Default::default()
    };
    let inc_diags = compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect_err("zero-cap dep calling direct rt_*/eco_* builtins must fail incremental build");
    assert_all_caps(&inc_diags, "incremental compile_package");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unowned_non_std_file_fails_closed_in_incremental_build() {
    let parent = fresh_temp_dir("unowned_incremental_fail_closed");
    let app_dir = parent.join("app");
    write_file(
        &parent.join("outside_fs.ichor"),
        r#"
import std::fs;
fn outside_read() -> i64 {
    let _ok = fs_exists("/etc/hosts");
    let _argc = rt_env_argc();
    return 0;
}
"#,
    );
    write_file(
        &app_dir.join("ichor.toml"),
        "[package]\nname = \"root_app\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &app_dir.join("src/main.ichor"),
        "import outside_fs;\nfn main() -> i64 { return outside_read(); }\n",
    );

    let graph = ichor_driver::PackageGraph::resolve(&app_dir.join("ichor.toml"))
        .expect("resolve app graph");
    assert!(
        graph.owner_of_file(&parent.join("outside_fs.ichor")).is_none(),
        "outside_fs.ichor should have no owner in PackageGraph"
    );

    let check_diags = check_package(&app_dir.join("ichor.toml"))
        .expect_err("unowned non-std file calling std::fs and rt_env_argc must fail check");
    assert!(
        check_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503(Fs) in check_package, got: {:?}",
        check_diags
    );
    assert!(
        check_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Env")),
        "expected E0503(Env) in check_package, got: {:?}",
        check_diags
    );

    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(parent.join("app_inc_bin")),
        cache_dir: Some(parent.join(".ichor-cache")),
        ..Default::default()
    };
    let inc_diags = compile_package(&app_dir.join("ichor.toml"), &inc_opts)
        .expect_err("unowned non-std file must fail closed in incremental build");
    assert!(
        inc_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Fs")),
        "expected E0503(Fs) in incremental build, got: {:?}",
        inc_diags
    );
    assert!(
        inc_diags
            .iter()
            .any(|d| d.code == "E0503" && d.message.contains("Env")),
        "expected E0503(Env) in incremental build, got: {:?}",
        inc_diags
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn zero_cap_dep_allows_pure_runtime_helpers_without_host_caps() {
    let dir = fresh_temp_dir("pure_helpers_zero_cap");
    write_file(
        &dir.join("ichor.toml"),
        r#"
[package]
name = "root_app"
version = "0.1.0"

[dependencies]
pure_dep = { path = "deps/pure_dep" }
"#,
    );
    write_file(
        &dir.join("src/main.ichor"),
        "import pure_dep;\nfn main() -> i64 { return pure_work(); }\n",
    );
    write_file(
        &dir.join("deps/pure_dep/ichor.toml"),
        "[package]\nname = \"pure_dep\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &dir.join("deps/pure_dep/src/lib.ichor"),
        r#"
import std::test;
fn pure_work() -> i64 {
    assert_true(true, "pure panic helper requires no host cap");
    let n = str_len("hello");
    return n;
}
"#,
    );

    check_package(&dir.join("ichor.toml"))
        .expect("zero-cap dep calling pure helpers (std::test / rt_panic_str / str_len) must pass");

    let inc_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("inc_bin")),
        cache_dir: Some(dir.join(".ichor-cache")),
        ..Default::default()
    };
    compile_package(&dir.join("ichor.toml"), &inc_opts)
        .expect("zero-cap dep calling pure helpers must pass incremental build");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_indirect_unsafe_and_extern_fnptr_calls_outside_unsafe() {
    // 1. Local variable holding `unsafe fn` called outside `unsafe` -> E0402
    let local_unsafe = concat!(
        // SAFETY-REVIEW: negative test fixture verifying E0402 on indirect unsafe fn call
        "unsafe fn danger(x: i64) -> i64 { return x + 1; }\n",
        "fn main() -> i64 {\n",
        "    let f = danger;\n",
        "    return f(41);\n",
        "}\n",
    );
    let diags = check_source(local_unsafe).expect_err("expected E0402");
    assert!(
        diags.iter().any(|d| d.code == "E0402"),
        "expected E0402 for local unsafe function pointer call, got: {:?}",
        diags
    );

    // 2. CallExpr returning `unsafe fn` called outside `unsafe` -> E0402
    let callexpr_unsafe = concat!(
        // SAFETY-REVIEW: negative test fixture verifying E0402 on CallExpr unsafe fn ptr
        "unsafe fn danger(x: i64) -> i64 { return x + 1; }\n",
        // SAFETY-REVIEW: negative test fixture returning unsafe fn pointer
        "fn get_fn() -> unsafe fn(i64) -> i64 { return danger; }\n",
        "fn main() -> i64 {\n",
        "    return get_fn()(41);\n",
        "}\n",
    );
    let diags = check_source(callexpr_unsafe).expect_err("expected E0402");
    assert!(
        diags.iter().any(|d| d.code == "E0402"),
        "expected E0402 for CallExpr unsafe function pointer call, got: {:?}",
        diags
    );

    // 3. Local variable holding `extern "C" fn` called outside `unsafe` -> E0403
    let local_extern = concat!(
        // SAFETY-REVIEW: negative test fixture verifying E0403 on indirect extern fn call
        "extern \"C\" fn labs(x: i64) -> i64;\n",
        "fn main() -> i64 {\n",
        "    let f = labs;\n",
        "    return f(-42);\n",
        "}\n",
    );
    let diags = check_source(local_extern).expect_err("expected E0403");
    assert!(
        diags.iter().any(|d| d.code == "E0403"),
        "expected E0403 for local extern fn ptr call, got: {:?}",
        diags
    );

    // 4. CallExpr invoking `extern "C" fn` outside `unsafe` -> E0403
    let callexpr_extern = concat!(
        // SAFETY-REVIEW: negative test fixture verifying E0403 on CallExpr extern fn ptr
        "extern \"C\" fn labs(x: i64) -> i64;\n",
        "fn main() -> i64 {\n",
        "    return (labs)(-42);\n",
        "}\n",
    );
    let diags = check_source(callexpr_extern).expect_err("expected E0403");
    assert!(
        diags.iter().any(|d| d.code == "E0403"),
        "expected E0403 for CallExpr extern fn ptr call, got: {:?}",
        diags
    );
}

#[test]
fn enforces_directional_fnptr_safety_subtyping() {
    // 1. Safe fn -> unsafe fn coercion is ALLOWED (both check and run)
    let safe_to_unsafe = concat!(
        "fn safe_inc(x: i64) -> i64 { return x + 1; }\n",
        // SAFETY-REVIEW: positive test fixture verifying safe-to-unsafe fn ptr coercion
        "fn apply_unsafe(f: unsafe fn(i64) -> i64, x: i64) -> i64 {\n",
        // SAFETY-REVIEW: test fixture calls unsafe fn ptr inside unsafe block
        "    return unsafe { f(x) };\n",
        "}\n",
        "fn main() -> i64 {\n",
        // SAFETY-REVIEW: test fixture assigns safe fn to unsafe fn ptr variable
        "    let fp: unsafe fn(i64) -> i64 = safe_inc;\n",
        // SAFETY-REVIEW: test fixture invokes unsafe fn ptr inside unsafe block
        "    let a = unsafe { fp(20) };\n",
        "    let b = apply_unsafe(safe_inc, 20);\n",
        "    if a == 21 && b == 21 { return 0; }\n",
        "    return 1;\n",
        "}\n",
    );
    check_source(safe_to_unsafe)
        .expect("safe-to-unsafe function pointer coercion should type-check");

    let dir = fresh_temp_dir("fnptr_safe_to_unsafe");
    let src_path = dir.join("main.ichor");
    let bin_path = dir.join("main_bin");
    write_file(&src_path, safe_to_unsafe);
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin_path.clone()),
        ..Default::default()
    };
    compile_file(&src_path, &opts)
        .expect("safe-to-unsafe function pointer program should compile");
    let status = Command::new(&bin_path).status().expect("run binary");
    assert!(status.success(), "expected exit 0, got {:?}", status);
    let _ = fs::remove_dir_all(&dir);

    // 2. Unsafe fn -> safe fn coercion is REJECTED (let binding -> E0205, argument -> E0226)
    let unsafe_to_safe_let = concat!(
        // SAFETY-REVIEW: negative test fixture verifying unsafe-to-safe fn ptr rejection
        "unsafe fn danger(x: i64) -> i64 { return x + 1; }\n",
        "fn main() -> i64 {\n",
        "    let f: fn(i64) -> i64 = danger;\n",
        "    return f(1);\n",
        "}\n",
    );
    let diags = check_source(unsafe_to_safe_let).expect_err("expected E0205");
    assert!(
        diags.iter().any(|d| d.code == "E0205"),
        "expected E0205 for unsafe -> safe let coercion, got: {:?}",
        diags
    );

    let unsafe_to_safe_arg = concat!(
        // SAFETY-REVIEW: negative test fixture verifying unsafe-to-safe fn arg rejection
        "unsafe fn danger(x: i64) -> i64 { return x + 1; }\n",
        "fn apply_safe(f: fn(i64) -> i64, x: i64) -> i64 { return f(x); }\n",
        "fn main() -> i64 { return apply_safe(danger, 1); }\n",
    );
    let diags = check_source(unsafe_to_safe_arg).expect_err("expected E0226");
    assert!(
        diags.iter().any(|d| d.code == "E0226"),
        "expected E0226 for unsafe -> safe arg coercion, got: {:?}",
        diags
    );

    // 3. Extern fn -> safe fn coercion is REJECTED
    let extern_to_safe = concat!(
        // SAFETY-REVIEW: negative test fixture verifying extern-to-safe fn ptr rejection
        "extern \"C\" fn labs(x: i64) -> i64;\n",
        "fn main() -> i64 {\n",
        "    let f: fn(i64) -> i64 = labs;\n",
        "    return f(-1);\n",
        "}\n",
    );
    let diags = check_source(extern_to_safe).expect_err("expected E0205");
    assert!(
        diags.iter().any(|d| d.code == "E0205"),
        "expected E0205 for extern -> safe coercion, got: {:?}",
        diags
    );
}

#[test]
fn enforces_unsafe_boundary_on_methods_assoc_fns_and_effects() {
    // 1. Unsafe method call outside unsafe -> E0402
    let unsafe_method = concat!(
        "struct S { v: i64 }\n",
        "impl S {\n",
        // SAFETY-REVIEW: negative test fixture verifying E0402 on unsafe method call
        "    unsafe fn peek(&self) -> i64 { return self.v; }\n",
        "}\n",
        "fn main() -> i64 { let s = S { v: 1 }; return s.peek(); }\n",
    );
    let diags = check_source(unsafe_method).expect_err("expected E0402");
    assert!(
        diags.iter().any(|d| d.code == "E0402"),
        "expected E0402 for unsafe method call, got: {:?}",
        diags
    );

    // 2. Unsafe associated function call outside unsafe -> E0402
    let unsafe_assoc = concat!(
        "struct S { v: i64 }\n",
        "impl S {\n",
        // SAFETY-REVIEW: negative test fixture verifying E0402 on unsafe associated fn call
        "    unsafe fn raw(x: i64) -> i64 { return x; }\n",
        "}\n",
        "fn main() -> i64 { return S::raw(1); }\n",
    );
    let diags = check_source(unsafe_assoc).expect_err("expected E0402");
    assert!(
        diags.iter().any(|d| d.code == "E0402"),
        "expected E0402 for unsafe associated fn call, got: {:?}",
        diags
    );

    // 3. Unsafe effect operation call outside unsafe -> E0402
    let unsafe_effect = concat!(
        "effect LowLevel {\n",
        // SAFETY-REVIEW: negative test fixture verifying E0402 on unsafe effect op
        "    unsafe fn poke(x: i64) -> i64;\n",
        "}\n",
        "struct H {}\n",
        "impl LowLevel for H {\n",
        // SAFETY-REVIEW: negative test fixture handler for unsafe effect op
        "    unsafe fn poke(x: i64) -> i64 { return x + 1; }\n",
        "}\n",
        "fn caller() -> i64 needs LowLevel { return LowLevel::poke(1); }\n",
        "fn main() -> i64 { provide LowLevel = H {} { return caller(); } }\n",
    );
    let diags = check_source(unsafe_effect).expect_err("expected E0402");
    assert!(
        diags.iter().any(|d| d.code == "E0402"),
        "expected E0402 for unsafe effect operation call, got: {:?}",
        diags
    );

    // 4. Valid callers wrapping all of the above in `unsafe` pass check and run
    let valid_wrapped = concat!(
        // SAFETY-REVIEW: positive test fixture for unsafe fn called indirectly inside unsafe
        "unsafe fn danger(x: i64) -> i64 { return x + 1; }\n",
        "struct S { v: i64 }\n",
        "impl S {\n",
        // SAFETY-REVIEW: positive test fixture for unsafe method called inside unsafe
        "    unsafe fn peek(&self) -> i64 { return self.v; }\n",
        // SAFETY-REVIEW: positive test fixture for unsafe associated fn called inside unsafe
        "    unsafe fn raw(x: i64) -> i64 { return x * 2; }\n",
        "}\n",
        "effect LowLevel {\n",
        // SAFETY-REVIEW: positive test fixture for unsafe effect op called inside unsafe
        "    unsafe fn poke(x: i64) -> i64;\n",
        "}\n",
        "struct H {}\n",
        "impl LowLevel for H {\n",
        // SAFETY-REVIEW: positive test fixture handler for unsafe effect op
        "    unsafe fn poke(x: i64) -> i64 { return x + 5; }\n",
        "}\n",
        "fn call_effect() -> i64 needs LowLevel {\n",
        // SAFETY-REVIEW: positive test fixture calling unsafe effect op inside unsafe block
        "    return unsafe { LowLevel::poke(10) };\n",
        "}\n",
        "fn main() -> i64 {\n",
        "    let f = danger;\n",
        "    let s = S { v: 7 };\n",
        "    let h = H {};\n",
        // SAFETY-REVIEW: positive test fixture calling unsafe ops inside unsafe block
        "    let a = unsafe { f(9) + s.peek() + S::raw(5) };\n",
        "    let b = provide LowLevel = h { call_effect() };\n",
        "    if a == 27 && b == 15 { return 0; }\n",
        "    return 1;\n",
        "}\n",
    );
    check_source(valid_wrapped).expect("wrapped unsafe calls should type-check");

    let dir = fresh_temp_dir("valid_wrapped_unsafe");
    let src_path = dir.join("main.ichor");
    let bin_path = dir.join("main_bin");
    write_file(&src_path, valid_wrapped);
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin_path.clone()),
        ..Default::default()
    };
    compile_file(&src_path, &opts).expect("wrapped unsafe calls should compile");
    let status = Command::new(&bin_path).status().expect("run binary");
    assert!(status.success(), "expected exit 0, got {:?}", status);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn closure_inside_unsafe_block_resets_unsafe_depth_for_check_and_compile() {
    // 1. Closure inside unsafe block dereferencing raw pointer without inner unsafe -> E0401 in both check and compile
    let bad_closure = concat!(
        "fn main() -> i64 {\n",
        "    let x: i64 = 42;\n",
        // SAFETY-REVIEW: negative test fixture verifying closure does not inherit unsafe_depth
        "    let res = unsafe {\n",
        "        let p: *const i64 = &x as *const i64;\n",
        "        let g = |q: *const i64| *q;\n",
        "        g(p)\n",
        "    };\n",
        "    return res;\n",
        "}\n",
    );
    let check_diags = check_source(bad_closure).expect_err("expected check_source E0401");
    assert!(
        check_diags.iter().any(|d| d.code == "E0401"),
        "expected E0401 from check_source, got: {:?}",
        check_diags
    );

    let dir = fresh_temp_dir("closure_in_unsafe");
    let bad_path = dir.join("bad.ichor");
    write_file(&bad_path, bad_closure);
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(dir.join("bad_bin")),
        ..Default::default()
    };
    let compile_diags = compile_file(&bad_path, &opts).expect_err("expected compile_file E0401");
    assert!(
        compile_diags.iter().any(|d| d.code == "E0401"),
        "expected E0401 from compile_file, got: {:?}",
        compile_diags
    );

    // 2. Closure with explicit inner unsafe block passes check and run, and outer unsafe_depth is restored afterward
    let good_closure = concat!(
        "fn main() -> i64 {\n",
        "    let x: i64 = 42;\n",
        // SAFETY-REVIEW: positive test fixture verifying inner unsafe in closure and restored outer unsafe_depth
        "    let res = unsafe {\n",
        "        let p: *const i64 = &x as *const i64;\n",
        // SAFETY-REVIEW: positive test fixture with explicit inner unsafe block in closure
        "        let g = |q: *const i64| unsafe { *q };\n",
        "        let v1 = g(p);\n",
        "        let v2 = *p;\n",
        "        v1 - v2\n",
        "    };\n",
        "    return res;\n",
        "}\n",
    );
    check_source(good_closure).expect("closure with inner unsafe should type-check");
    let good_path = dir.join("good.ichor");
    let good_bin = dir.join("good_bin");
    write_file(&good_path, good_closure);
    let good_opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(good_bin.clone()),
        ..Default::default()
    };
    compile_file(&good_path, &good_opts).expect("closure with inner unsafe should compile");
    let status = Command::new(&good_bin).status().expect("run binary");
    assert!(status.success(), "expected exit 0, got {:?}", status);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unsafe_boundary_diagnostics_render_safety_slugs_in_compact_and_json() {
    let cases = [
        (
            "tests/conformance/security/raw_ptr_deref_denied.ichor",
            "E0401",
            "unsafe_raw_ptr_deref",
        ),
        (
            "tests/conformance/security/unsafe_fn_call_denied.ichor",
            "E0402",
            "unsafe_fn_call",
        ),
        (
            "tests/conformance/security/extern_ffi_call_denied.ichor",
            "E0403",
            "unsafe_extern_ffi_call",
        ),
        (
            "tests/conformance/security/static_mut_access_denied.ichor",
            "E0404",
            "unsafe_static_mut_access",
        ),
    ];

    for (rel_path, code, expected_slug) in cases {
        let fixture = workspace_root().join(rel_path);
        let src = fs::read_to_string(&fixture).expect("read fixture");
        let diags = check_file(&fixture).expect_err("expected unsafe boundary error");
        let target: Vec<_> = diags.into_iter().filter(|d| d.code == code).collect();
        assert!(!target.is_empty(), "expected {} for {}", code, rel_path);

        let mut sources = std::collections::HashMap::new();
        sources.insert(fixture.display().to_string(), src);

        let compact = ichor_span::render_diagnostics_with_format(
            &sources,
            &fixture.display().to_string(),
            &target,
            &ichor_span::RenderOptions {
                format: ichor_span::OutputFormat::Compact,
                ..Default::default()
            },
        );
        assert!(
            compact.contains(&format!("error[{}/{}]", code, expected_slug)),
            "expected compact slug `{}/{}` in:\n{}",
            code,
            expected_slug,
            compact
        );
        assert!(
            !compact.contains("c_backend_") && !compact.contains("c_compiler_"),
            "unexpected C-backend slug in compact output:\n{}",
            compact
        );

        let json_str = ichor_span::render_diagnostics_with_format(
            &sources,
            &fixture.display().to_string(),
            &target,
            &ichor_span::RenderOptions {
                format: ichor_span::OutputFormat::Json,
                ..Default::default()
            },
        );
        let parsed: serde_json::Value = serde_json::from_str(&json_str).expect("valid json");
        assert_eq!(parsed["diagnostics"][0]["code"], code);
        assert_eq!(parsed["diagnostics"][0]["code_name"], expected_slug);
        assert_eq!(parsed["diagnostics"][0]["category"], "type");
    }
}


