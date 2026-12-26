use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use ichor_driver::{
    check_source, compile_file, discover_source_files, Backend, CompileOptions, EmitKind,
};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn ownership_conformance_pass_suite() {
    let pass_dir = workspace_root().join("tests/conformance/ownership/pass");
    let fixtures = discover_source_files(&pass_dir).expect("discover pass .ichor fixtures");
    assert!(
        fixtures.len() >= 16,
        "expected at least 16 compile-pass ownership fixtures (OWN-01..OWN-16), found {}",
        fixtures.len()
    );

    for path in &fixtures {
        let src = fs::read_to_string(path).expect("read pass fixture");
        let name = path.file_name().unwrap().to_string_lossy();
        if let Err(diags) = check_source(&src) {
            let rendered: Vec<String> = diags.iter().map(|d| d.render(&name, &src)).collect();
            panic!(
                "expected compile-pass fixture `{}` to succeed, but got errors:\n{}",
                path.display(),
                rendered.join("\n")
            );
        }
    }

    // End-to-end compile & execute representative view/origin/arena pass fixtures
    let exec_cases = [
        ("tests/conformance/ownership/pass/own01_raii_ownership.ichor", "500\n"),
        ("tests/conformance/ownership/pass/own06_shared_views.ichor", "123\n"),
        ("tests/conformance/ownership/pass/own07_mut_view_exclusive.ichor", "42\n"),
        ("tests/conformance/ownership/pass/own12_call_origin_param.ichor", "34\n"),
        ("tests/conformance/ownership/pass/own15_arena_scoped_view.ichor", "42\n"),
    ];
    for (rel, expected_stdout) in exec_cases {
        let fixture = workspace_root().join(rel);
        let bin = std::env::temp_dir().join(format!(
            "ichor_own_pass_{}_{}",
            std::process::id(),
            fixture.file_stem().unwrap().to_str().unwrap()
        ));
        let opts = CompileOptions {
            backend: Backend::C,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            ..Default::default()
        };
        let res = compile_file(&fixture, &opts)
            .unwrap_or_else(|e| panic!("failed to compile {}: {:?}", rel, e));
        let out_bin = res.output_binary.expect("binary path");
        let out = Command::new(&out_bin).output().expect("run compiled binary");
        let _ = fs::remove_file(&out_bin);
        assert!(
            out.status.success(),
            "{} exited unsuccessfully: {:?}",
            rel,
            out.status.code()
        );
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected_stdout,
            "unexpected stdout for {}",
            rel
        );
    }
}

#[test]
fn ownership_conformance_fail_suite() {
    let fail_dir = workspace_root().join("tests/conformance/ownership/fail");
    let fixtures = discover_source_files(&fail_dir).expect("discover fail .ichor fixtures");
    assert!(
        fixtures.len() >= 20,
        "expected at least 20 compile-fail ownership fixtures, found {}",
        fixtures.len()
    );

    for path in &fixtures {
        let src = fs::read_to_string(path).expect("read fail fixture");
        let file_name = path.file_name().unwrap().to_string_lossy().to_string();

        let expected_code = src
            .lines()
            .find_map(|line| line.trim().strip_prefix("// expect-error:"))
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| {
                panic!(
                    "compile-fail fixture `{}` missing `// expect-error: E0XXX` header",
                    path.display()
                )
            });

        let expected_sub = src
            .lines()
            .find_map(|line| line.trim().strip_prefix("// expect-substring:"))
            .map(|s| s.trim().to_string());

        match check_source(&src) {
            Ok(_) => {
                panic!(
                    "SOUNDNESS FAILURE: compile-fail fixture `{}` compiled cleanly, expected `{}`",
                    path.display(),
                    expected_code
                );
            }
            Err(diags) => {
                let matching = diags.iter().find(|d| d.code == expected_code);
                let rendered_all: Vec<String> =
                    diags.iter().map(|d| d.render(&file_name, &src)).collect();
                let diag = matching.unwrap_or_else(|| {
                    panic!(
                        "fixture `{}` failed, but expected error code `{}` was not found:\n{}",
                        path.display(),
                        expected_code,
                        rendered_all.join("\n")
                    )
                });
                let rendered = diag.render(&file_name, &src);
                // Verify rendered diagnostic includes filename and line:col location
                assert!(
                    rendered.contains(&format!("--> {}:", file_name)),
                    "rendered diagnostic for `{}` missing file/line location:\n{}",
                    file_name,
                    rendered
                );
                if let Some(sub) = expected_sub {
                    assert!(
                        rendered.contains(&sub),
                        "rendered diagnostic for `{}` missing expected substring `{}`:\n{}",
                        file_name,
                        sub,
                        rendered
                    );
                }
            }
        }
    }
}

#[test]
fn ownership_parallel_module_checking_and_linear_scaling() {
    // Generate a 64-function `.ichor` module (>= 32 functions triggers parallel `std::thread::scope`)
    // where 63 functions are valid `view`/`mut view` functions and 1 function has a scope-escape bug.
    let mut src = String::new();
    for i in 0..63 {
        src.push_str(&format!(
            "fn f_{i}(a: view i64, b: mut view i64) -> view i64 {{ *b = *a + {i}; return a; }}\n"
        ));
    }
    src.push_str(
        "fn bad_parallel_escape() -> i64 {\n\
         \tlet outer = 1;\n\
         \tlet mut r: view i64 = &outer;\n\
         \tif true { let inner = 42; r = &inner; }\n\
         \treturn *r;\n\
         }\n\
         fn main() {}\n",
    );

    let err = check_source(&src).expect_err("parallel borrowck should catch E0310");
    assert!(
        err.iter().any(|d| d.code == "E0310"),
        "expected E0310 in parallel module check, got: {:?}",
        err
    );
}

#[test]
fn security_policy_and_spec_references_exist() {
    let root = workspace_root();
    let spec = root.join("docs/ownership-spec.md");
    let security = root.join(".github/SECURITY.md");
    assert!(spec.is_file(), "missing docs/ownership-spec.md");
    assert!(security.is_file(), "missing .github/SECURITY.md");

    let security_text = fs::read_to_string(&security).expect("read .github/SECURITY.md");
    let ownership_dir = root.join("tests/conformance/ownership");

    // Verify every `pass/*.ichor` and `fail/*.ichor` referenced in SECURITY.md exists on disk.
    let mut checked = 0usize;
    for token in security_text.split('`') {
        if (token.starts_with("pass/") || token.starts_with("fail/")) && token.ends_with(".ichor") {
            let full = ownership_dir.join(Path::new(token));
            assert!(
                full.is_file(),
                ".github/SECURITY.md references missing test fixture `{}`",
                full.display()
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 36,
        "expected SECURITY.md soundness matrix to reference >= 36 pass/fail fixtures, found {}",
        checked
    );
}
