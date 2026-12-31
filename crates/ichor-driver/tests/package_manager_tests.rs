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
    build_workspace, check_package, pkg_add, pkg_audit, pkg_fetch, pkg_info, pkg_init, pkg_lock,
    pkg_publish, pkg_remove, pkg_update, pkg_why, render_diagnostics, test_workspace,
    toolchain_install, toolchain_pin, toolchain_verify, AddOptions, Backend, CompileOptions,
    ExecCommandExt, Lockfile, Manifest, PublishOptions, ResolveOptions, LOCKFILE_FILENAME,
    MANIFEST_FILENAME,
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

    // Verify shared root ichor.lock has SHA-256 entries for both members
    let lock_src = fs::read_to_string(ws.join(LOCKFILE_FILENAME)).expect("read lock");
    let lock = Lockfile::parse(&lock_src, &ws.join(LOCKFILE_FILENAME)).expect("parse lock");
    assert_eq!(lock.packages.len(), 2);
    for p in &lock.packages {
        assert!(
            p.checksum.starts_with("sha256:") && p.checksum.len() == 7 + 64,
            "expected sha256 digest, got {}",
            p.checksum
        );
    }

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

    // 2. Tamper with cached/local artifact file -> `--locked` MUST FAIL with checksum mismatch
    write_file(
        &dep_dir.join("src/lib.ichor"),
        "fn version_code() -> i64 { return 999; }\n",
    );
    let err_tamper = pkg_fetch(&app_manifest, true, true)
        .expect_err("locked fetch must fail when artifact checksum changes");
    assert!(
        err_tamper
            .iter()
            .any(|d| d.message.contains("SHA-256 checksum mismatch") && d.message.contains("dep_a")),
        "expected actionable checksum mismatch error, got: {:?}",
        err_tamper
    );

    // Re-lock to accept change
    pkg_lock(&app_manifest, false, true).expect("re-lock");
    pkg_fetch(&app_manifest, true, true).expect("locked fetch succeeds after re-lock");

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
    let pin_msg = toolchain_pin(&mp, "0.1.0", Some("stable")).expect("pin 0.1.0");
    assert!(pin_msg.contains("Pinned toolchain version `0.1.0`"));
    let inst_msg = toolchain_install("0.1.0", false).expect("install 0.1.0");
    assert!(inst_msg.contains("0.1.0"));
    let ver_ok = toolchain_verify(&mp).expect("verify 0.1.0");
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
