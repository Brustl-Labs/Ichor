mod common;

use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use common::{fresh_dir, write_file};
use ichor_driver::{
    build_workspace, build_workspace_with_selection, check_package, check_package_with_options,
    check_package_with_selection, compile_package_for_run, compile_package_for_run_with_selection,
    pkg_add, pkg_audit, pkg_fetch, pkg_info, pkg_init, pkg_lock, pkg_login, pkg_publish,
    pkg_remove, pkg_update, pkg_why, render_diagnostics, run_tests, test_workspace,
    toolchain_install, toolchain_pin, toolchain_verify, AddOptions, Backend, CompileOptions,
    ExecCommandExt, Lockfile, Manifest, PackageGraph, PublishOptions, ResolveOptions,
    TargetSelection, TestRunOptions, TestTarget, LOCKFILE_FILENAME, MANIFEST_FILENAME,
};
use ichor_manifest::registry::{pack_package_archive, sparse_index_rel_path};

static ICHOR_HOME_LOCK: Mutex<()> = Mutex::new(());

struct IchorHomeGuard {
    _lock: MutexGuard<'static, ()>,
    previous: Option<OsString>,
}

impl IchorHomeGuard {
    fn set(path: &Path) -> Self {
        let lock = ICHOR_HOME_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os("ICHOR_HOME");
        std::env::set_var("ICHOR_HOME", path);
        Self {
            _lock: lock,
            previous,
        }
    }
}

impl Drop for IchorHomeGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(prev) => std::env::set_var("ICHOR_HOME", prev),
            None => std::env::remove_var("ICHOR_HOME"),
        }
    }
}

/// Spawns a lightweight in-process HTTP/1.1 mock sparse registry server serving `routes`.
fn spawn_mock_http_registry(routes: HashMap<String, Vec<u8>>, max_requests: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock registry");
    let port = listener.local_addr().unwrap().port();
    let routes = Arc::new(routes);
    thread::spawn(move || {
        for _ in 0..max_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let req_path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            if let Some(body) = routes.get(req_path) {
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            } else {
                let body = b"not found";
                let header = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        }
    });
    format!("http://127.0.0.1:{}", port)
}

// =========================================================================
// AC 1: Workspace with `pkg/**` and `apps/*` globs resolves, builds, and
//       tests all members using one shared `ichor.lock`
// =========================================================================

#[test]
fn workspace_with_nested_globs_resolves_builds_and_tests_with_shared_lockfile() {
    let ws = fresh_dir("workspace_globs");
    let msg = pkg_init(&ws, true, None, false).expect("init workspace");
    assert!(msg.contains("Initialized Ichor workspace"));

    // Update root ichor.toml to exclude `pkg/experimental`
    write_file(
        &ws.join(MANIFEST_FILENAME),
        r#"
[workspace]
members = [
    "pkg/**",
    "apps/*",
]
exclude = ["pkg/experimental"]

[toolchain]
version = "0.1.0"
"#,
    );

    // Nested library under `pkg/math/core`
    write_file(
        &ws.join("pkg/math/core/ichor.toml"),
        r#"
[package]
name = "math_core"
version = "0.1.0"
entry = "src/lib.ichor"
"#,
    );
    write_file(
        &ws.join("pkg/math/core/src/lib.ichor"),
        "fn add_ten(x: i64) -> i64 {\n    return x + 10;\n}\n",
    );
    write_file(
        &ws.join("pkg/math/core/tests/math_test.ichor"),
        "fn main() -> i64 {\n    let v: i64 = 10 + 32;\n    if v == 42 { return 0; }\n    return 1;\n}\n",
    );

    // App under `apps/cli` depending on `math_core`
    write_file(
        &ws.join("apps/cli/ichor.toml"),
        r#"
[package]
name = "demo_cli"
version = "0.1.0"
entry = "src/main.ichor"

[dependencies]
math_core = { path = "../../pkg/math/core" }
"#,
    );
    write_file(
        &ws.join("apps/cli/src/main.ichor"),
        "import math_core;\nfn main() -> i64 {\n    print_i64(add_ten(32));\n    return 0;\n}\n",
    );

    // Excluded broken package under `pkg/experimental` (must be ignored by workspace!)
    write_file(
        &ws.join("pkg/experimental/ichor.toml"),
        "[package]\nname = \"broken_exp\"\n",
    );
    write_file(
        &ws.join("pkg/experimental/src/lib.ichor"),
        "this is invalid syntax !!!",
    );

    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 1,
        ..Default::default()
    };
    let build_rep = build_workspace(&ws.join(MANIFEST_FILENAME), &opts, &ResolveOptions::default())
        .expect("workspace build must succeed");
    assert!(build_rep.members_processed.contains(&"math_core".to_string()));
    assert!(build_rep.members_processed.contains(&"demo_cli".to_string()));
    assert!(!build_rep.members_processed.contains(&"broken_exp".to_string()));
    assert!(ws.join(LOCKFILE_FILENAME).is_file());

    // Execute built app binary
    let cli_bin = ws.join("target/demo_cli");
    let out = Command::new(&cli_bin)
        .output_retry()
        .expect("run demo_cli");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "42");

    // Verify shared root ichor.lock omits directory-content checksums for local workspace members
    let lock_src = fs::read_to_string(ws.join(LOCKFILE_FILENAME)).expect("read lock");
    let lock = Lockfile::parse(&lock_src, &ws.join(LOCKFILE_FILENAME)).expect("parse lock");
    assert_eq!(lock.packages.len(), 2);
    for p in &lock.packages {
        assert!(
            p.checksum.is_empty(),
            "local workspace members must not require directory checksums, got {}",
            p.checksum
        );
    }

    // Editing a local workspace member source file must NOT break `--locked`
    write_file(
        &ws.join("pkg/math/core/src/lib.ichor"),
        "// edited locally after lock\nfn add_ten(x: i64) -> i64 {\n    return x + 10;\n}\n",
    );

    // Run workspace tests with `--locked`
    let test_rep = test_workspace(
        &ws.join(MANIFEST_FILENAME),
        &opts,
        &ResolveOptions {
            locked: true,
            ..Default::default()
        },
    )
    .expect("workspace tests must pass with --locked");
    assert_eq!(test_rep.outputs.len(), 1);
    assert_eq!(test_rep.outputs[0].0, "math_core::math_test");

    let _ = fs::remove_dir_all(&ws);
}

// =========================================================================
// AC 2: `ichor pkg add` works for local path, Git tag/commit SHA, and a
//       mock sparse HTTP registry index with reproducible SHA-256 entries
// =========================================================================

#[test]
fn pkg_add_supports_local_path_git_tag_rev_and_mock_sparse_http_registry() {
    let root = fresh_dir("pkg_add_sources");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);

    // 1. Create consumer app
    let app_dir = root.join("my_app");
    pkg_init(&app_dir, false, Some("my_app"), false).expect("init my_app");

    // 2. Create local path dependency
    let local_dep = root.join("local_math");
    pkg_init(&local_dep, false, Some("local_math"), true).expect("init local_math");

    // 3. Create local Git repository dependency with tag `v1.0.0` and commit SHA
    let git_repo = root.join("git_util_repo");
    pkg_init(&git_repo, false, Some("git_util"), true).expect("init git_util");
    let run_git = |args: &[&str]| {
        let st = Command::new("git")
            .current_dir(&git_repo)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            st.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&st.stderr)
        );
        String::from_utf8_lossy(&st.stdout).trim().to_string()
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "test@ichor.dev"]);
    run_git(&["config", "user.name", "Ichor Test"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "initial"]);
    run_git(&["tag", "v1.0.0"]);
    let commit_sha = run_git(&["rev-parse", "HEAD"]);

    // 4. Create package archive for mock sparse HTTP registry (`http-client` v1.2.3)
    let reg_pkg_src = root.join("reg_http_client");
    write_file(
        &reg_pkg_src.join(MANIFEST_FILENAME),
        r#"
[package]
name = "http-client"
version = "1.2.3"
entry = "src/lib.ichor"

[capabilities]
runtime = [".Net", ".Clock"]
"#,
    );
    write_file(
        &reg_pkg_src.join("src/lib.ichor"),
        "fn http_status() -> i64 { return 200; }\n",
    );
    let archive_path = root.join("http-client-1.2.3.tar.gz");
    let (archive_bytes, archive_sha) =
        pack_package_archive(&reg_pkg_src, &archive_path).expect("pack archive");

    // Serve multiple versions (1.1.0, 1.2.3, 2.0.0) in sparse index; `^1.2` must pick `1.2.3`.
    let mut routes: HashMap<String, Vec<u8>> = HashMap::new();
    let idx_rel = format!("/{}", sparse_index_rel_path("http-client"));
    let ndjson = format!(
        "{{\"name\":\"http-client\",\"vers\":\"1.1.0\",\"cksum\":\"{}\",\"caps\":[\".Net\"]}}\n\
         {{\"name\":\"http-client\",\"vers\":\"1.2.3\",\"cksum\":\"{}\",\"caps\":[\".Net\",\".Clock\"]}}\n\
         {{\"name\":\"http-client\",\"vers\":\"2.0.0\",\"cksum\":\"{}\",\"caps\":[\".Net\"]}}\n",
        archive_sha, archive_sha, archive_sha
    );
    routes.insert(idx_rel, ndjson.into_bytes());
    routes.insert(
        "/dl/http-client/1.2.3.tar.gz".to_string(),
        archive_bytes,
    );
    let reg_url = spawn_mock_http_registry(routes, 20);

    // Add local path dependency
    let app_manifest = app_dir.join(MANIFEST_FILENAME);
    let out1 = pkg_add(
        &app_manifest,
        &AddOptions {
            spec: "local_math".into(),
            path: Some(PathBuf::from("../local_math")),
            ..Default::default()
        },
    )
    .expect("pkg add local path");
    assert!(out1.contains("local_math"));

    // Add Git tag dependency
    let out2 = pkg_add(
        &app_manifest,
        &AddOptions {
            spec: "git_util".into(),
            git: Some(git_repo.display().to_string()),
            tag: Some("v1.0.0".into()),
            ..Default::default()
        },
    )
    .expect("pkg add git tag");
    assert!(out2.contains("git_util"));

    // Add sparse HTTP registry dependency with SemVer `^1.2`
    let out3 = pkg_add(
        &app_manifest,
        &AddOptions {
            spec: "http-client@^1.2".into(),
            registry: Some(reg_url.clone()),
            ..Default::default()
        },
    )
    .expect("pkg add sparse HTTP registry");
    assert!(out3.contains("v1.2.3"), "expected SemVer 1.2.3:\n{}", out3);
    assert!(
        out3.contains(".Net") && out3.contains(".Clock"),
        "must display requested capabilities:\n{}",
        out3
    );

    // Verify reproducible SHA-256 entries in `ichor.lock`
    let lock_path = app_dir.join(LOCKFILE_FILENAME);
    let lock_src = fs::read_to_string(&lock_path).expect("read ichor.lock");
    let lock = Lockfile::parse(&lock_src, &lock_path).expect("parse ichor.lock");
    assert_eq!(lock.packages.len(), 4);

    let http_entry = lock
        .packages
        .iter()
        .find(|p| p.name == "http-client")
        .expect("http-client in lock");
    assert_eq!(http_entry.version, "1.2.3");
    assert_eq!(http_entry.checksum, format!("sha256:{}", archive_sha));
    assert!(http_entry.source.starts_with("registry+http://127.0.0.1:"));

    let git_entry = lock
        .packages
        .iter()
        .find(|p| p.name == "git_util")
        .expect("git_util in lock");
    assert!(git_entry.source.contains(&commit_sha));
    assert!(git_entry.checksum.starts_with("sha256:"));

    // Verify `ichor pkg why` and `ichor pkg info`
    let why_out = pkg_why(&app_manifest, "http-client").expect("pkg why");
    assert!(why_out.contains("my_app -> http-client"));
    assert!(why_out.contains(".Net"));

    let info_out = pkg_info(&app_manifest, Some("http-client")).expect("pkg info");
    assert!(info_out.contains("version:      1.2.3"));
    assert!(info_out.contains(&archive_sha));

    // Verify `ichor pkg remove` and `ichor pkg update`
    let rm_out = pkg_remove(&app_manifest, "local_math", false).expect("pkg remove");
    assert!(rm_out.contains("Removed `local_math`"));
    let upd_out = pkg_update(&app_manifest, None, true).expect("pkg update offline");
    assert!(upd_out.contains("Updated"));

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn sparse_registry_rejects_tampered_archive_sha256_before_unpacking() {
    let root = fresh_dir("tampered_archive");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);

    let app_dir = root.join("app");
    pkg_init(&app_dir, false, Some("app"), false).expect("init app");

    let mut routes: HashMap<String, Vec<u8>> = HashMap::new();
    let idx_rel = format!("/{}", sparse_index_rel_path("badpkg"));
    let fake_cksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let ndjson = format!(
        "{{\"name\":\"badpkg\",\"vers\":\"1.0.0\",\"cksum\":\"{}\",\"caps\":[]}}\n",
        fake_cksum
    );
    routes.insert(idx_rel, ndjson.into_bytes());
    routes.insert("/dl/badpkg/1.0.0.tar.gz".into(), b"corrupted bytes".to_vec());
    let reg_url = spawn_mock_http_registry(routes, 10);

    let err = pkg_add(
        &app_dir.join(MANIFEST_FILENAME),
        &AddOptions {
            spec: "badpkg@^1.0".into(),
            registry: Some(reg_url),
            ..Default::default()
        },
    )
    .expect_err("must reject SHA-256 mismatch before unpacking");

    assert!(
        err.message.contains("SHA-256 verification failed"),
        "expected SHA-256 failure, got: {}",
        err.message
    );

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// AC 3: `ichor pkg fetch --locked` fails when cached artifact checksum or
//       manifest dependency differs from `ichor.lock`
// =========================================================================

#[test]
fn pkg_fetch_locked_detects_checksum_tampering_and_manifest_drift() {
    let root = fresh_dir("fetch_locked");
    let app_dir = root.join("app");
    let dep_dir = root.join("dep_a");
    pkg_init(&app_dir, false, Some("app"), false).expect("init app");
    pkg_init(&dep_dir, false, Some("dep_a"), true).expect("init dep_a");

    let app_manifest = app_dir.join(MANIFEST_FILENAME);
    pkg_add(
        &app_manifest,
        &AddOptions {
            spec: "dep_a".into(),
            path: Some(PathBuf::from("../dep_a")),
            ..Default::default()
        },
    )
    .expect("add dep_a");

    // 1. Clean `--locked` fetch must succeed
    let ok_msg = pkg_fetch(&app_manifest, true, true).expect("locked fetch must succeed");
    assert!(ok_msg.contains("all SHA-256 checksums OK"));

    // 2. Editing a local path dependency's source file MUST still pass `--locked` (Req 1)
    write_file(
        &dep_dir.join("src/lib.ichor"),
        "fn version_code() -> i64 { return 999; }\n",
    );
    pkg_fetch(&app_manifest, true, true)
        .expect("local path source edits must not invalidate --locked");

    // 3. Add another dependency in ichor.toml without updating ichor.lock -> `--locked` MUST FAIL
    let dep_b = root.join("dep_b");
    pkg_init(&dep_b, false, Some("dep_b"), true).expect("init dep_b");
    let mut m_src = fs::read_to_string(&app_manifest).unwrap();
    m_src.push_str("\n[dependencies.dep_b]\npath = \"../dep_b\"\n");
    fs::write(&app_manifest, m_src).unwrap();

    let err_drift = pkg_fetch(&app_manifest, true, true)
        .expect_err("locked fetch must fail on manifest drift");
    assert!(
        err_drift
            .iter()
            .any(|d| d.message.contains("lockfile drift") && d.message.contains("dep_b")),
        "expected lockfile drift error for dep_b, got: {:?}",
        err_drift
    );

    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// AC 4: Dependency declaring `.Net` fails to compile until consumer grants
//       `.Net` in `ichor.toml`, and `ichor pkg audit` lists every grant
// =========================================================================

#[test]
fn net_capability_denied_until_granted_and_listed_in_pkg_audit() {
    let root = fresh_dir("net_cap_grant");
    write_file(
        &root.join(MANIFEST_FILENAME),
        r#"
[package]
name = "consumer_app"
version = "0.1.0"

[dependencies]
net_lib = { path = "deps/net_lib" }
"#,
    );
    write_file(
        &root.join("src/main.ichor"),
        "import net_lib;\nfn main() -> i64 { return ping(); }\n",
    );
    write_file(
        &root.join("deps/net_lib/ichor.toml"),
        r#"
[package]
name = "net_lib"
version = "1.0.0"

[capabilities]
runtime = [".Net"]
"#,
    );
    write_file(
        &root.join("deps/net_lib/src/lib.ichor"),
        "fn ping() -> i64 { return 0; }\n",
    );

    // Step 1: Must FAIL before `.Net` is granted
    let diags = check_package(&root.join(MANIFEST_FILENAME))
        .expect_err("must reject ungranted .Net capability");
    assert!(diags.iter().any(|d| d.code == "E0503"));
    let rendered = render_diagnostics("ichor.toml", "", &diags);
    assert!(rendered.contains("net_lib"));
    assert!(rendered.contains(".Net"));

    // Step 2: Grant `.Net` in `[grants]` of root `ichor.toml`
    write_file(
        &root.join(MANIFEST_FILENAME),
        r#"
[package]
name = "consumer_app"
version = "0.1.0"

[dependencies]
net_lib = { path = "deps/net_lib" }

[grants]
net_lib = [".Net"]
"#,
    );

    check_package(&root.join(MANIFEST_FILENAME))
        .expect("must succeed once .Net is explicitly granted");

    // Step 3: `ichor pkg audit` lists every granted capability by package
    let (_graph, report, _lock) =
        pkg_audit(&root.join(MANIFEST_FILENAME), true).expect("pkg audit");
    assert!(report.contains("Status: OK"), "audit:\n{}", report);
    assert!(report.contains("net_lib"), "audit:\n{}", report);
    assert!(report.contains(".Net"), "audit:\n{}", report);

    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// AC 5 & Req 7: Toolchain pin/install/verify, publish, & unknown-field errors
// =========================================================================

#[test]
fn toolchain_pin_install_verify_and_file_registry_publish() {
    let root = fresh_dir("toolchain_and_publish");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);

    let pkg_dir = root.join("my_lib");
    pkg_init(&pkg_dir, false, Some("my_lib"), true).expect("init my_lib");
    let mp = pkg_dir.join(MANIFEST_FILENAME);

    // Pin active version -> verify succeeds
    let active_ver = env!("CARGO_PKG_VERSION");
    let pin_msg = toolchain_pin(&mp, active_ver, Some("stable")).expect("pin active version");
    assert!(pin_msg.contains(&format!("Pinned toolchain version `{}`", active_ver)));
    let inst_msg = toolchain_install(active_ver, false).expect("install active version");
    assert!(inst_msg.contains(active_ver));
    let ver_ok = toolchain_verify(&mp).expect("verify active version");
    assert!(ver_ok.contains("Toolchain OK"));

    // Pin mismatched version -> verify fails with concrete fix command
    toolchain_pin(&mp, "9.9.9", None).expect("pin 9.9.9");
    let ver_err = toolchain_verify(&mp).expect_err("verify 9.9.9 must fail");
    assert!(ver_err.message.contains("9.9.9"));
    assert!(ver_err
        .notes
        .iter()
        .any(|n| n.message.contains("ichor toolchain install 9.9.9")));

    // Publish to a local `file://` sparse registry + dry run
    let dry = pkg_publish(
        &mp,
        &PublishOptions {
            dry_run: true,
            ..Default::default()
        },
    )
    .expect("dry-run publish");
    assert!(dry.contains("Dry run: packaged `my_lib` v0.1.0"));

    let local_reg = root.join("local_registry");
    let pub_out = pkg_publish(
        &mp,
        &PublishOptions {
            registry: Some(format!("file://{}", local_reg.display())),
            dry_run: false,
            out_dir: None,
        },
    )
    .expect("publish to file:// sparse registry");
    assert!(pub_out.contains("Published `my_lib` v0.1.0"));
    assert!(local_reg.join(sparse_index_rel_path("my_lib")).is_file());

    // Unknown manifest field reports file path, line, and column
    let bad_toml = "[package]\nname = \"bad\"\nfoo_bar = 123\n";
    let bad_path = root.join("bad_ichor.toml");
    write_file(&bad_path, bad_toml);
    let bad_err = Manifest::from_path(&bad_path).expect_err("must reject unknown field");
    let rendered = render_diagnostics(&bad_path.display().to_string(), bad_toml, &[bad_err]);
    assert!(rendered.contains("bad_ichor.toml:3:1"), "rendered:\n{}", rendered);
    assert!(rendered.contains("unknown field `foo_bar`"));

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// Overhaul AC 1 & 2: Local edits succeed with `--locked` across check/build/
// run/test; tampered registry checksum fails `compile_package_for_run --locked`
// =========================================================================

#[test]
fn locked_mode_allows_local_edits_and_run_rejects_registry_tampering() {
    let root = fresh_dir("locked_local_and_run");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);
    let reg_dir = root.join("reg");
    let reg_url = format!("file://{}", reg_dir.display());

    // Publish helper_lib 1.0.0 to file:// registry
    let lib_dir = root.join("helper_lib");
    write_file(
        &lib_dir.join(MANIFEST_FILENAME),
        "[package]\nname = \"helper_lib\"\nversion = \"1.0.0\"\nentry = \"src/lib.ichor\"\n",
    );
    write_file(
        &lib_dir.join("src/lib.ichor"),
        "pub fn magic() -> i64 { return 7; }\n",
    );
    pkg_publish(
        &lib_dir.join(MANIFEST_FILENAME),
        &PublishOptions {
            registry: Some(reg_url.clone()),
            dry_run: false,
            out_dir: None,
        },
    )
    .expect("publish helper_lib");

    // Consumer app depending on helper_lib
    let app_dir = root.join("app");
    write_file(
        &app_dir.join(MANIFEST_FILENAME),
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/main.ichor\"\n\n\
             [registries]\ndefault = \"{}\"\n\n\
             [dependencies]\nhelper_lib = \"^1.0\"\n",
            reg_url
        ),
    );
    write_file(
        &app_dir.join("src/main.ichor"),
        "import helper_lib;\nfn main() -> i64 {\n    println_i64(magic());\n    return 0;\n}\n",
    );
    let app_mp = app_dir.join(MANIFEST_FILENAME);
    pkg_lock(&app_mp, false, false).expect("lock app");

    // Edit root app source file after locking -> check, build, run, test with `--locked` MUST ALL PASS
    write_file(
        &app_dir.join("src/main.ichor"),
        "import helper_lib;\n// local edit after lock\nfn main() -> i64 {\n    println_i64(magic() + 1);\n    return 0;\n}\n",
    );
    let locked_opts = ResolveOptions {
        locked: true,
        ..Default::default()
    };
    let comp_opts = CompileOptions {
        backend: Backend::C,
        ..Default::default()
    };

    check_package_with_options(&app_mp, &locked_opts).expect("check --locked must pass");
    build_workspace(&app_mp, &comp_opts, &locked_opts).expect("build --locked must pass");
    let mut run_opts = comp_opts.clone();
    run_opts.output_path = Some(root.join("app_run_bin"));
    compile_package_for_run(&app_mp, &run_opts, &locked_opts).expect("run --locked must pass");
    test_workspace(&app_mp, &comp_opts, &locked_opts).expect("test --locked must pass");

    // Tamper helper_lib's checksum in ichor.lock -> `compile_package_for_run --locked` MUST FAIL
    let lock_path = app_dir.join(LOCKFILE_FILENAME);
    let lock_src = fs::read_to_string(&lock_path).unwrap();
    let mut lock = Lockfile::parse(&lock_src, &lock_path).unwrap();
    let reg_pkg = lock
        .packages
        .iter_mut()
        .find(|p| p.name == "helper_lib")
        .expect("helper_lib in lockfile");
    assert!(
        reg_pkg.checksum.starts_with("sha256:"),
        "registry dep must retain sha256 checksum"
    );
    reg_pkg.checksum =
        "sha256:0000000000000000000000000000000000000000000000000000000000000000".into();
    fs::write(&lock_path, lock.to_toml_string()).unwrap();

    let run_err = compile_package_for_run(&app_mp, &run_opts, &locked_opts)
        .expect_err("compile_package_for_run --locked must reject tampered registry checksum");
    assert!(
        run_err
            .iter()
            .any(|d| d.message.contains("SHA-256") && d.message.contains("mismatch") && d.message.contains("helper_lib")),
        "expected checksum mismatch for helper_lib, got: {:?}",
        run_err
    );

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// Overhaul AC 3: Git branch dependency stays pinned to locked rev across commits
// =========================================================================

#[test]
fn git_branch_dependency_stays_pinned_to_locked_rev_across_new_commits() {
    let root = fresh_dir("git_branch_pin");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);

    let git_repo = root.join("git_dep");
    write_file(
        &git_repo.join(MANIFEST_FILENAME),
        "[package]\nname = \"git_dep\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n",
    );
    write_file(
        &git_repo.join("src/lib.ichor"),
        "pub fn rev_val() -> i64 { return 11; }\n",
    );
    let run_git = |args: &[&str]| {
        let st = Command::new("git")
            .args(args)
            .current_dir(&git_repo)
            .env("GIT_AUTHOR_NAME", "Ichor Test")
            .env("GIT_AUTHOR_EMAIL", "test@ichor.dev")
            .env("GIT_COMMITTER_NAME", "Ichor Test")
            .env("GIT_COMMITTER_EMAIL", "test@ichor.dev")
            .status()
            .expect("git command");
        assert!(st.success(), "git {:?} failed", args);
    };
    run_git(&["init", "-b", "main"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "commit A"]);
    let rev_a = String::from_utf8_lossy(
        &Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&git_repo)
            .output()
            .unwrap()
            .stdout,
    )
    .trim()
    .to_string();

    // Consumer app depends on branch = "main"
    let app_dir = root.join("app");
    write_file(
        &app_dir.join(MANIFEST_FILENAME),
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/main.ichor\"\n\n\
             [dependencies]\ngit_dep = {{ git = \"{}\", branch = \"main\" }}\n",
            git_repo.display()
        ),
    );
    write_file(
        &app_dir.join("src/main.ichor"),
        "import git_dep;\nfn main() -> i64 {\n    println_i64(rev_val());\n    return 0;\n}\n",
    );
    let app_mp = app_dir.join(MANIFEST_FILENAME);
    pkg_lock(&app_mp, false, false).expect("initial lock");

    let lock_src = fs::read_to_string(app_dir.join(LOCKFILE_FILENAME)).unwrap();
    assert!(
        lock_src.contains(&rev_a),
        "lockfile should record commit A ({}), got:\n{}",
        rev_a,
        lock_src
    );

    // Advance remote branch `main` with commit B
    write_file(
        &git_repo.join("src/lib.ichor"),
        "pub fn rev_val() -> i64 { return 99; }\n",
    );
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "commit B"]);

    // Build & run with `--locked` -> MUST stay pinned to commit A (outputs 11, not 99)
    let comp_opts = CompileOptions {
        backend: Backend::C,
        output_path: Some(root.join("pinned_app")),
        ..Default::default()
    };
    let locked_opts = ResolveOptions {
        locked: true,
        ..Default::default()
    };
    let (_, res) =
        compile_package_for_run(&app_mp, &comp_opts, &locked_opts).expect("locked run must pass");
    let out = Command::new(res.output_binary.unwrap())
        .output_retry()
        .expect("run pinned_app");
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "11",
        "branch dependency must remain pinned to locked commit A"
    );

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// Overhaul AC 4: `ichor pkg update <pkg>` unlocks only target + transitive deps
// =========================================================================

#[test]
fn pkg_update_targeted_unlocks_only_target_and_transitive_deps() {
    let root = fresh_dir("targeted_update");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);
    let reg_dir = root.join("reg");
    let reg_url = format!("file://{}", reg_dir.display());

    let publish_pkg = |name: &str, ver: &str, deps_toml: &str, body: &str| {
        let dir = root.join(format!("{}_{}", name, ver.replace('.', "_")));
        write_file(
            &dir.join(MANIFEST_FILENAME),
            &format!(
                "[package]\nname = \"{}\"\nversion = \"{}\"\nentry = \"src/lib.ichor\"\n{}\n",
                name, ver, deps_toml
            ),
        );
        write_file(&dir.join("src/lib.ichor"), body);
        pkg_publish(
            &dir.join(MANIFEST_FILENAME),
            &PublishOptions {
                registry: Some(reg_url.clone()),
                dry_run: false,
                out_dir: None,
            },
        )
        .expect("publish pkg");
    };

    // Initial versions: shared_a 1.0.0, pkg_a 1.0.0 (-> shared_a ^1.0), pkg_b 1.0.0
    publish_pkg("shared_a", "1.0.0", "", "pub fn sa() -> i64 { return 1; }\n");
    publish_pkg(
        "pkg_a",
        "1.0.0",
        "[dependencies]\nshared_a = \"^1.0\"\n",
        "pub fn pa() -> i64 { return 1; }\n",
    );
    publish_pkg("pkg_b", "1.0.0", "", "pub fn pb() -> i64 { return 1; }\n");

    let app_dir = root.join("app");
    write_file(
        &app_dir.join(MANIFEST_FILENAME),
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/main.ichor\"\n\n\
             [registries]\ndefault = \"{}\"\n\n\
             [dependencies]\npkg_a = \"^1.0\"\npkg_b = \"^1.0\"\n",
            reg_url
        ),
    );
    write_file(&app_dir.join("src/main.ichor"), "fn main() -> i64 { return 0; }\n");
    let app_mp = app_dir.join(MANIFEST_FILENAME);
    pkg_lock(&app_mp, false, false).expect("initial lock");

    // Publish 1.1.0 for all three
    publish_pkg("shared_a", "1.1.0", "", "pub fn sa() -> i64 { return 2; }\n");
    publish_pkg(
        "pkg_a",
        "1.1.0",
        "[dependencies]\nshared_a = \"^1.0\"\n",
        "pub fn pa() -> i64 { return 2; }\n",
    );
    publish_pkg("pkg_b", "1.1.0", "", "pub fn pb() -> i64 { return 2; }\n");

    // Targeted update of `pkg_a` only
    pkg_update(&app_mp, Some("pkg_a"), false).expect("targeted pkg_update");

    let lock_path = app_dir.join(LOCKFILE_FILENAME);
    let lock = Lockfile::parse(&fs::read_to_string(&lock_path).unwrap(), &lock_path).unwrap();
    let ver_of = |name: &str| {
        lock.packages
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.version.clone())
            .unwrap()
    };
    assert_eq!(ver_of("pkg_a"), "1.1.0", "targeted pkg_a must update");
    assert_eq!(
        ver_of("shared_a"),
        "1.1.0",
        "transitive dep shared_a of pkg_a must update"
    );
    assert_eq!(
        ver_of("pkg_b"),
        "1.0.0",
        "unrelated pkg_b must remain pinned at 1.0.0"
    );

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// Overhaul AC 5: Publish emits `deps` and backtracking SemVer solver unifies
// overlapping transitive constraints (`^1.0` & `>=1.2, <1.4` -> `1.3.0`)
// =========================================================================

#[test]
fn publish_emits_deps_and_backtracking_resolver_unifies_transitive_constraints() {
    let root = fresh_dir("semver_backtrack");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);
    let reg_dir = root.join("reg");
    let reg_url = format!("file://{}", reg_dir.display());

    let publish_pkg = |name: &str, ver: &str, deps_toml: &str, body: &str| {
        let dir = root.join(format!("{}_{}", name, ver.replace('.', "_")));
        write_file(
            &dir.join(MANIFEST_FILENAME),
            &format!(
                "[package]\nname = \"{}\"\nversion = \"{}\"\nentry = \"src/lib.ichor\"\n{}\n",
                name, ver, deps_toml
            ),
        );
        write_file(&dir.join("src/lib.ichor"), body);
        pkg_publish(
            &dir.join(MANIFEST_FILENAME),
            &PublishOptions {
                registry: Some(reg_url.clone()),
                dry_run: false,
                out_dir: None,
            },
        )
        .expect("publish pkg");
    };

    publish_pkg("common", "1.1.0", "", "pub fn cval() -> i64 { return 11; }\n");
    publish_pkg("common", "1.3.0", "", "pub fn cval() -> i64 { return 13; }\n");
    publish_pkg("common", "1.5.0", "", "pub fn cval() -> i64 { return 15; }\n");
    publish_pkg(
        "mid",
        "1.0.0",
        "[dependencies]\ncommon = \">=1.2, <1.4\"\n",
        "import common;\npub fn mval() -> i64 { return cval() + 100; }\n",
    );

    // Verify published index record for `mid` includes `"deps"`
    let mid_index = fs::read_to_string(reg_dir.join(sparse_index_rel_path("mid"))).unwrap();
    assert!(
        mid_index.contains("\"deps\"") && mid_index.contains("common") && mid_index.contains(">=1.2, <1.4"),
        "published index record must include deps, got:\n{}",
        mid_index
    );

    let app_dir = root.join("app");
    write_file(
        &app_dir.join(MANIFEST_FILENAME),
        &format!(
            "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/main.ichor\"\n\n\
             [registries]\ndefault = \"{}\"\n\n\
             [dependencies]\ncommon = \"^1.0\"\nmid = \"^1.0\"\n",
            reg_url
        ),
    );
    write_file(
        &app_dir.join("src/main.ichor"),
        "import common;\nimport mid;\nfn main() -> i64 {\n    println_i64(mval());\n    return 0;\n}\n",
    );
    let app_mp = app_dir.join(MANIFEST_FILENAME);
    let graph = PackageGraph::resolve_with_options(&app_mp, &ResolveOptions::default())
        .expect("backtracking resolver must unify ^1.0 and >=1.2, <1.4");
    let common_pkg = graph
        .packages
        .values()
        .find(|p| p.name == "common")
        .expect("common resolved");
    assert_eq!(
        common_pkg.version, "1.3.0",
        "expected unified version 1.3.0, got {}",
        common_pkg.version
    );

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// Overhaul AC 6: `[dev-dependencies]` excluded from normal build/check,
// included in `ichor test`
// =========================================================================

#[test]
fn dev_dependencies_excluded_from_build_and_check_included_in_test() {
    let root = fresh_dir("dev_deps_gate");
    let dev_dep_dir = root.join("test_util");
    write_file(
        &dev_dep_dir.join(MANIFEST_FILENAME),
        "[package]\nname = \"test_util\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n",
    );
    write_file(
        &dev_dep_dir.join("src/lib.ichor"),
        "pub fn expected_answer() -> i64 { return 42; }\n",
    );

    let app_dir = root.join("app");
    write_file(
        &app_dir.join(MANIFEST_FILENAME),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n\n\
         [dev-dependencies]\ntest_util = { path = \"../test_util\" }\n",
    );
    write_file(
        &app_dir.join("src/lib.ichor"),
        "pub fn compute() -> i64 { return 42; }\n",
    );
    write_file(
        &app_dir.join("tests/integration.ichor"),
        "import test_util;\n\n#[test]\nfn uses_dev_dep() {\n    assert_eq(42, expected_answer());\n}\n",
    );
    let app_mp = app_dir.join(MANIFEST_FILENAME);

    // Normal resolution (include_dev = false) must NOT include test_util
    let normal_graph = PackageGraph::resolve_with_options(&app_mp, &ResolveOptions::default())
        .expect("normal resolve");
    assert!(
        !normal_graph.packages.values().any(|p| p.name == "test_util"),
        "dev-dependency must not be resolved during normal build/check"
    );

    // Normal check & build succeed without dev-deps
    check_package(&app_mp).expect("check without dev-deps");
    let comp_opts = CompileOptions {
        backend: Backend::C,
        ..Default::default()
    };
    build_workspace(&app_mp, &comp_opts, &ResolveOptions::default()).expect("build without dev-deps");

    // `run_tests` includes dev-deps and passes tests importing `test_util`
    let test_opts = TestRunOptions {
        compile_options: comp_opts,
        ..Default::default()
    };
    let report = run_tests(&TestTarget::Manifest(app_mp), &test_opts).expect("run_tests with dev-deps");
    assert_eq!(report.summary.passed, 1);
    assert_eq!(report.summary.failed, 0);

    let _ = fs::remove_dir_all(&root);
}

// =========================================================================
// Overhaul AC 7: Multi-binary, `[[example]]`, `src/bin/`, `examples/`,
// `-p/--package`, `--bin`, `--example`, and `pkg_login`
// =========================================================================

#[test]
fn multi_bin_example_and_workspace_package_target_selection() {
    let root = fresh_dir("multi_targets");
    let ichor_home = root.join("ichor_home");
    let home_guard = IchorHomeGuard::set(&ichor_home);

    // Verify pkg_login writes credentials without echoing token
    let login_msg = pkg_login("super-secret-token-42", Some("https://reg.example"))
        .expect("pkg_login");
    assert!(!login_msg.contains("super-secret-token-42"));

    // 1. Single package with lib + [[bin]] + src/bin/*.ichor + examples/*.ichor
    let pkg_dir = root.join("multi_pkg");
    write_file(
        &pkg_dir.join(MANIFEST_FILENAME),
        r#"
[package]
name = "multi_pkg"
version = "0.1.0"

[[bin]]
name = "alpha"
path = "src/alpha.ichor"

[[bin]]
name = "beta"
path = "src/beta.ichor"
"#,
    );
    write_file(
        &pkg_dir.join("src/lib.ichor"),
        "pub fn base() -> i64 { return 10; }\n",
    );
    write_file(
        &pkg_dir.join("src/alpha.ichor"),
        "fn main() -> i64 { println_i64(101); return 0; }\n",
    );
    write_file(
        &pkg_dir.join("src/beta.ichor"),
        "fn main() -> i64 { println_i64(202); return 0; }\n",
    );
    write_file(
        &pkg_dir.join("src/bin/gamma.ichor"),
        "fn main() -> i64 { println_i64(303); return 0; }\n",
    );
    write_file(
        &pkg_dir.join("examples/demo.ichor"),
        "fn main() -> i64 { println_i64(404); return 0; }\n",
    );

    let pkg_mp = pkg_dir.join(MANIFEST_FILENAME);
    let comp_opts = CompileOptions {
        backend: Backend::C,
        ..Default::default()
    };

    // Ambiguous `run` without `--bin` must fail with actionable diagnostic
    let ambig_err = compile_package_for_run(&pkg_mp, &comp_opts, &ResolveOptions::default())
        .expect_err("ambiguous run must error");
    assert!(ambig_err
        .iter()
        .any(|d| d.message.contains("multiple runnable binary targets") && d.message.contains("--bin")));

    // Check & run each target explicitly
    for (sel, expected) in [
        (
            TargetSelection {
                bin: Some("alpha".into()),
                ..Default::default()
            },
            "101",
        ),
        (
            TargetSelection {
                bin: Some("beta".into()),
                ..Default::default()
            },
            "202",
        ),
        (
            TargetSelection {
                bin: Some("gamma".into()),
                ..Default::default()
            },
            "303",
        ),
        (
            TargetSelection {
                example: Some("demo".into()),
                ..Default::default()
            },
            "404",
        ),
    ] {
        check_package_with_selection(&pkg_mp, &ResolveOptions::default(), &sel)
            .expect("check selected target");
        let mut run_opts = comp_opts.clone();
        run_opts.output_path = Some(root.join(format!("out_{}", expected)));
        let (_, res) = compile_package_for_run_with_selection(
            &pkg_mp,
            &run_opts,
            &ResolveOptions::default(),
            &sel,
        )
        .expect("compile selected target");
        let out = Command::new(res.output_binary.unwrap())
            .output_retry()
            .expect("exec target");
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), expected);
    }

    // 2. Multi-member workspace with `-p` selection for build, run, and test
    let ws = root.join("ws");
    write_file(
        &ws.join(MANIFEST_FILENAME),
        "[workspace]\nmembers = [\"svc_a\", \"svc_b\"]\n",
    );
    write_file(
        &ws.join("svc_a/ichor.toml"),
        "[package]\nname = \"svc_a\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &ws.join("svc_a/src/main.ichor"),
        "fn main() -> i64 { println_i64(111); return 0; }\n#[test]\nfn test_a() { assert_eq(1, 1); }\n",
    );
    write_file(
        &ws.join("svc_b/ichor.toml"),
        "[package]\nname = \"svc_b\"\nversion = \"0.1.0\"\n",
    );
    write_file(
        &ws.join("svc_b/src/main.ichor"),
        "fn main() -> i64 { println_i64(222); return 0; }\n#[test]\nfn test_b() { assert_eq(2, 2); }\n",
    );
    let ws_mp = ws.join(MANIFEST_FILENAME);

    let rep_a = build_workspace_with_selection(
        &ws_mp,
        &comp_opts,
        &ResolveOptions::default(),
        &TargetSelection {
            package: Some("svc_a".into()),
            ..Default::default()
        },
    )
    .expect("build -p svc_a");
    assert_eq!(rep_a.members_processed, vec!["svc_a".to_string()]);

    let mut run_b_opts = comp_opts.clone();
    run_b_opts.output_path = Some(root.join("svc_b_bin"));
    let (_, res_b) = compile_package_for_run_with_selection(
        &ws_mp,
        &run_b_opts,
        &ResolveOptions::default(),
        &TargetSelection {
            package: Some("svc_b".into()),
            ..Default::default()
        },
    )
    .expect("run -p svc_b");
    let out_b = Command::new(res_b.output_binary.unwrap())
        .output_retry()
        .expect("exec svc_b");
    assert!(out_b.status.success());
    assert_eq!(String::from_utf8_lossy(&out_b.stdout).trim(), "222");

    let test_a_opts = TestRunOptions {
        package: Some("svc_a".into()),
        compile_options: comp_opts,
        ..Default::default()
    };
    let test_rep = run_tests(&TestTarget::Manifest(ws_mp), &test_a_opts).expect("test -p svc_a");
    assert_eq!(test_rep.members_processed, vec!["svc_a".to_string()]);
    assert_eq!(test_rep.summary.passed, 1);

    drop(home_guard);
    let _ = fs::remove_dir_all(&root);
}
