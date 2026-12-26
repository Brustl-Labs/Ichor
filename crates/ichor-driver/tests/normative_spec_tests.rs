use std::path::{Path, PathBuf};

use ichor_driver::{check_file_with_options, check_source_with_options, CheckOptions};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn collect_ichor_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(collect_ichor_files(&path));
        } else if path.extension().and_then(|e| e.to_str()) == Some("ichor") {
            files.push(path);
        }
    }
    files.sort();
    files
}

#[test]
fn all_normative_spec_pass_fixtures_pass_ichor_check() {
    let pass_dir = workspace_root().join("tests/conformance/spec/pass");
    let fixtures = collect_ichor_files(&pass_dir);
    assert!(fixtures.len() >= 10, "expected at least 10 normative pass fixtures");

    for fixture in fixtures {
        let res = check_file_with_options(&fixture, &CheckOptions::default());
        assert!(
            res.is_ok(),
            "positive spec fixture `{}` failed ichor check: {:#?}",
            fixture.display(),
            res.err()
        );
    }
}

#[test]
fn all_normative_spec_fail_fixtures_emit_structured_diagnostics() {
    let fail_dir = workspace_root().join("tests/conformance/spec/fail");
    let fixtures = collect_ichor_files(&fail_dir);
    assert!(fixtures.len() >= 14, "expected at least 14 negative spec fixtures");

    for fixture in fixtures {
        let err = check_file_with_options(&fixture, &CheckOptions::default()).expect_err(&format!(
            "negative spec fixture `{}` unexpectedly passed ichor check",
            fixture.display()
        ));
        assert!(
            !err.is_empty(),
            "negative spec fixture `{}` returned empty diagnostics",
            fixture.display()
        );
        assert!(
            err.iter().any(|d| d.code.starts_with("E0")),
            "negative spec fixture `{}` did not emit an E0xxx diagnostic: {:#?}",
            fixture.display(),
            err
        );
    }
}

#[test]
fn generic_borrow_by_default_collections_pass_ichor_check() {
    let root = workspace_root();
    for rel in [
        "std/collections/vec.ichor",
        "std/collections/map.ichor",
        "std/collections/vec_generic_test.ichor",
    ] {
        let path = root.join(rel);
        let res = check_file_with_options(&path, &CheckOptions::default());
        assert!(
            res.is_ok(),
            "`{}` failed ichor check: {:#?}",
            rel,
            res.err()
        );
    }
}

#[test]
fn normative_semantic_diagnostics_e0244_e0245_e0246_e0500() {
    // E0244: non-exhaustive match
    let non_exhaustive = r#"
enum Color { Red, Green, Blue }
fn f(c: Color) -> i64 {
    match c {
        Color::Red => 1
    }
}
"#;
    let diags = check_source_with_options(non_exhaustive, "e0244.ichor", &CheckOptions::default())
        .expect_err("expected E0244");
    assert!(
        diags.iter().any(|d| d.code == "E0244"),
        "expected E0244, got: {:#?}",
        diags
    );

    // E0245: `?` outside fails function or try block
    let unhandled_try = r#"
struct Err {}
fn may_fail() -> i64 fails Err { 1 }
fn caller() -> i64 {
    let x = may_fail()?
    x
}
"#;
    let diags = check_source_with_options(unhandled_try, "e0245.ichor", &CheckOptions::default())
        .expect_err("expected E0245");
    assert!(
        diags.iter().any(|d| d.code == "E0245"),
        "expected E0245, got: {:#?}",
        diags
    );

    // E0246: missing trait method in impl
    let missing_method = r#"
trait Greeter {
    fn greet(self: Self) -> i64
}
struct Person {}
impl Greeter for Person {}
"#;
    let diags = check_source_with_options(missing_method, "e0246.ichor", &CheckOptions::default())
        .expect_err("expected E0246");
    assert!(
        diags.iter().any(|d| d.code == "E0246"),
        "expected E0246, got: {:#?}",
        diags
    );

    // E0500: missing effect capability
    let missing_effect = r#"
effect Logger {
    fn log(msg: str)
}
fn do_log() needs Logger {
    Logger::log("hi")
}
fn caller() {
    do_log()
}
"#;
    let diags = check_source_with_options(missing_effect, "e0500.ichor", &CheckOptions::default())
        .expect_err("expected E0500");
    assert!(
        diags.iter().any(|d| d.code == "E0500"),
        "expected E0500, got: {:#?}",
        diags
    );
}

#[test]
fn normative_borrow_by_default_and_explicit_move_semantics() {
    let valid_borrow = r#"
struct Buf { len: i64 }
fn inspect(b: Buf) -> i64 { b.len }
fn consume(move b: Buf) -> i64 { b.len }
fn ok() -> i64 {
    let b = Buf { len: 42 }
    let a = inspect(b)
    let c = inspect(b)
    let d = consume(move b)
    a + c + d
}
"#;
    assert!(
        check_source_with_options(valid_borrow, "borrow_ok.ichor", &CheckOptions::default()).is_ok()
    );

    let use_after_explicit_move = r#"
struct Buf { len: i64 }
fn inspect(b: Buf) -> i64 { b.len }
fn consume(move b: Buf) -> i64 { b.len }
fn bad() -> i64 {
    let b = Buf { len: 42 }
    let _ = consume(move b)
    inspect(b)
}
"#;
    let diags = check_source_with_options(
        use_after_explicit_move,
        "move_bad.ichor",
        &CheckOptions::default(),
    )
    .expect_err("expected E0301 use after explicit move");
    assert!(
        diags.iter().any(|d| d.code == "E0301"),
        "expected E0301, got: {:#?}",
        diags
    );
}
