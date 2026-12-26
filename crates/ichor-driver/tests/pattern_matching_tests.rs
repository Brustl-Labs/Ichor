use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_source, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_pat_bin_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ))
}

fn execute_binary(bin: &Path) -> Output {
    const MAX_ATTEMPTS: usize = 50;
    for attempt in 0..MAX_ATTEMPTS {
        match Command::new(bin).output() {
            Ok(out) => return out,
            Err(err)
                if (err.kind() == std::io::ErrorKind::ExecutableFileBusy
                    || err.raw_os_error() == Some(26))
                    && attempt + 1 < MAX_ATTEMPTS =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(err) => panic!("failed to execute compiled binary: {:?}", err),
        }
    }
    unreachable!()
}

fn compile_and_run(source: &str, backend: Backend) -> (i32, String) {
    let bin = temp_bin_path("pat");
    let opts = CompileOptions {
        backend,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    if let Err(diags) = compile_source(source, &opts) {
        panic!(
            "compilation failed ({:?}):\n{}",
            backend,
            render_diagnostics("test.ichor", source, &diags)
        );
    }
    let out = execute_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    (code, stdout)
}

#[test]
fn e2e_07_nested_pattern_and_struct_match() {
    let src = r#"
struct Point {
    x: i64,
    y: i64,
}

enum Shape {
    Origin,
    At(Point),
    Labeled { name_id: i64, pos: Point },
}

fn classify(s: Shape) -> i64 {
    match s {
        Shape::Origin => 0,
        Shape::At(Point { x: 0, y: 0 }) => 1,
        Shape::At(Point { x: 0, y }) => 10 + y,
        Shape::At(Point { x, y: 0 }) => 20 + x,
        Shape::At(Point { x, y }) => x * 100 + y,
        Shape::Labeled { name_id: 1, pos: Point { x, y } } => 1000 + x + y,
        Shape::Labeled { name_id, pos: Point { x, .. } } => name_id * 10 + x,
    }
}

fn classify_point(p: Point) -> i64 {
    match p {
        Point { x: 0, y: 0 } => 0,
        Point { x, y: 0 } => x,
        Point { x: 0, y } => y * 2,
        Point { x, y } => x + y,
    }
}

fn main() -> i64 {
    let a = classify(Shape::Origin);
    let b = classify(Shape::At(Point { x: 0, y: 0 }));
    let c = classify(Shape::At(Point { x: 0, y: 7 }));
    let d = classify(Shape::At(Point { x: 5, y: 0 }));
    let e = classify(Shape::At(Point { x: 3, y: 4 }));
    let f = classify(Shape::Labeled { name_id: 1, pos: Point { x: 2, y: 3 } });
    let g = classify(Shape::Labeled { name_id: 4, pos: Point { x: 6, y: 9 } });
    let h = classify_point(Point { x: 0, y: 5 });

    if a != 0 { return 1; }
    if b != 1 { return 2; }
    if c != 17 { return 3; }
    if d != 25 { return 4; }
    if e != 304 { return 5; }
    if f != 1005 { return 6; }
    if g != 46 { return 7; }
    if h != 10 { return 8; }
    return 0;
}
"#;
    for backend in [Backend::Cranelift, Backend::C] {
        let (code, _) = compile_and_run(src, backend);
        assert_eq!(code, 0, "failed on backend {:?}", backend);
    }
}

#[test]
fn e2e_08_or_pattern_with_binding() {
    let src = r#"
enum Event {
    Click(i64),
    Tap(i64),
    Key { code: i64 },
    Quit,
}

fn extract_id(ev: Event) -> i64 {
    match ev {
        Event::Click(v) | Event::Tap(v) | Event::Key { code: v } => v * 2,
        Event::Quit => 0,
    }
}

fn main() -> i64 {
    let r1 = extract_id(Event::Click(5));
    let r2 = extract_id(Event::Tap(11));
    let r3 = extract_id(Event::Key { code: 21 });
    let r4 = extract_id(Event::Quit);

    if r1 != 10 { return 1; }
    if r2 != 22 { return 2; }
    if r3 != 42 { return 3; }
    if r4 != 0 { return 4; }
    return 0;
}
"#;
    for backend in [Backend::Cranelift, Backend::C] {
        let (code, _) = compile_and_run(src, backend);
        assert_eq!(code, 0, "failed on backend {:?}", backend);
    }
}

#[test]
fn e2e_float_char_range_array_and_guarded_fallthrough() {
    let src = r#"
fn match_float(x: f64) -> i64 {
    match x {
        0.5 => 1,
        2.25 => 2,
        _ => 3,
    }
}

fn match_char(c: char) -> i64 {
    match c {
        'a' => 10,
        'z' => 20,
        _ => 30,
    }
}

fn match_range_with_guard(n: i64) -> i64 {
    match n {
        x if x > 100 => 999,
        1..=5 if n == 3 => 33,
        1..=5 => 15,
        6..10 => 69,
        _ => 0,
    }
}

fn match_array(arr: [i64; 3]) -> i64 {
    match arr {
        [1, b, 3] => b * 10,
        [a, 2, c] => a + c,
        _ => -1,
    }
}

fn main() -> i64 {
    if match_float(0.5) != 1 { return 1; }
    if match_float(2.25) != 2 { return 2; }
    if match_float(9.0) != 3 { return 3; }

    if match_char('a') != 10 { return 4; }
    if match_char('z') != 20 { return 5; }
    if match_char('m') != 30 { return 6; }

    if match_range_with_guard(150) != 999 { return 7; }
    if match_range_with_guard(3) != 33 { return 8; }
    if match_range_with_guard(4) != 15 { return 9; }
    if match_range_with_guard(7) != 69 { return 10; }
    if match_range_with_guard(10) != 0 { return 11; }

    if match_array([1, 7, 3]) != 70 { return 12; }
    if match_array([4, 2, 5]) != 9 { return 13; }
    if match_array([9, 9, 9]) != -1 { return 14; }
    return 0;
}
"#;
    for backend in [Backend::Cranelift, Backend::C] {
        let (code, _) = compile_and_run(src, backend);
        assert_eq!(code, 0, "failed on backend {:?}", backend);
    }
}

#[test]
fn soundness_s4_non_exhaustive_nested_pattern_rejected() {
    let src = r#"
enum Inner {
    A,
    B,
}

enum Outer {
    Wrap(Inner),
    Empty,
}

fn test_match(o: Outer) -> i64 {
    match o {
        Outer::Wrap(Inner::A) => 1,
        Outer::Empty => 2,
    }
}

fn main() -> i64 {
    return test_match(Outer::Empty);
}
"#;
    let diags = check_source(src).expect_err("expected S4 non-exhaustive nested pattern error");
    assert!(
        diags.iter().any(|d| d.code == "E0244"),
        "expected E0244, got: {:#?}",
        diags
    );
    assert!(
        diags
            .iter()
            .any(|d| d.code == "E0244" && d.message.contains("Outer::Wrap(Inner::B)")),
        "expected witness Outer::Wrap(Inner::B), got: {:#?}",
        diags
    );
}

#[test]
fn soundness_s5_mismatched_match_arm_types_rejected() {
    let src = r#"
enum Flag {
    On,
    Off,
}

fn test_match(f: Flag) -> i64 {
    let x = match f {
        Flag::On => 42,
        Flag::Off => true,
    };
    return x;
}

fn main() -> i64 {
    return test_match(Flag::On);
}
"#;
    let diags = check_source(src).expect_err("expected S5 mismatched match arm types error");
    assert!(
        diags.iter().any(|d| d.code == "E0203"),
        "expected E0203, got: {:#?}",
        diags
    );
}

#[test]
fn soundness_mismatched_if_expr_branches_rejected_and_never_coerced() {
    let bad_if = r#"
fn test_if(cond: bool) -> i64 {
    let x = if cond { 1 } else { true };
    return x;
}

fn main() -> i64 {
    return test_if(true);
}
"#;
    let diags = check_source(bad_if).expect_err("expected E0203 for mismatched if/else branches");
    assert!(
        diags.iter().any(|d| d.code == "E0203"),
        "expected E0203, got: {:#?}",
        diags
    );

    let never_ok = r#"
fn test_never(cond: bool) -> i64 {
    let x = if cond { 42 } else { return 0; };
    let y = match cond {
        true => x,
        false => { return 1; },
    };
    return y;
}

fn main() -> i64 {
    return test_never(true);
}
"#;
    check_source(never_ok).expect("expected Type::Never branches to coerce cleanly");
}

#[test]
fn soundness_or_pattern_inconsistent_bindings_rejected() {
    let missing_var = r#"
enum E {
    A(i64),
    B,
}

fn bad(e: E) -> i64 {
    match e {
        E::A(x) | E::B => x,
    }
}

fn main() -> i64 {
    return bad(E::B);
}
"#;
    let diags = check_source(missing_var).expect_err("expected E0252 for missing or-pattern var");
    assert!(
        diags.iter().any(|d| d.code == "E0252"),
        "expected E0252, got: {:#?}",
        diags
    );

    let mismatched_ty = r#"
enum E {
    A(i64),
    B(bool),
}

fn bad(e: E) -> i64 {
    match e {
        E::A(x) | E::B(x) => 1,
    }
}

fn main() -> i64 {
    return bad(E::A(1));
}
"#;
    let diags =
        check_source(mismatched_ty).expect_err("expected E0252 for incompatible or-pattern types");
    assert!(
        diags.iter().any(|d| d.code == "E0252"),
        "expected E0252, got: {:#?}",
        diags
    );
}

#[test]
fn soundness_s8_use_after_move_destructured_match_binding_rejected() {
    let src = r#"
struct Payload {
    value: i64,
}

enum Wrap {
    Has(Payload),
    Empty,
}

fn consume(p: Payload) -> i64 {
    return p.value;
}

fn bad(w: Wrap) -> i64 {
    match w {
        Wrap::Has(p) => {
            let a = consume(p);
            let b = consume(p);
            a + b
        }
        Wrap::Empty => 0,
    }
}

fn main() -> i64 {
    return bad(Wrap::Empty);
}
"#;
    let diags = check_source(src)
        .expect_err("expected S8 use-after-move on destructured match binding to fail");
    assert!(
        diags.iter().any(|d| d.code == "E0301"),
        "expected E0301 use-after-move, got: {:#?}",
        diags
    );
}

#[test]
fn unreachable_arm_emits_warning_without_failing_typeck() {
    let src = r#"
fn f(b: bool) -> i64 {
    match b {
        true => 1,
        false => 2,
        _ => 3,
    }
}
"#;
    let tokens = ichor_lexer::lex(src).unwrap();
    let ast = ichor_parser::parse(&tokens).unwrap();
    let typed = ichor_typeck::check_program(&ast).expect("valid program with unreachable arm");
    assert!(
        typed.warnings.iter().any(|w| w.code == "W0732"),
        "expected W0732 unreachable pattern warning, got: {:?}",
        typed.warnings
    );
}
