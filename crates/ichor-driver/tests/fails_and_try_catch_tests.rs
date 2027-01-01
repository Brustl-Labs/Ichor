use ichor_driver::{check_source, compile_source, Backend, CompileOptions};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn compile_and_run(source: &str, backend: Backend, opt_level: u8) -> (i32, String) {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let out = std::env::temp_dir().join(format!(
        "ichor_fails_test_{}_{}_{}_{}",
        std::process::id(),
        id,
        match backend {
            Backend::C => "c",
            Backend::Cranelift => "cl",
            Backend::Native => "nat",
            Backend::Llvm => "llvm",
            Backend::Auto => "auto",
        },
        opt_level
    ));
    let opts = CompileOptions {
        backend,
        opt_level,
        output_path: Some(out.clone()),
        ..CompileOptions::default()
    };
    if let Err(diags) = compile_source(source, &opts) {
        let rendered: Vec<String> = diags.iter().map(|d| d.render(source, "<test>")).collect();
        panic!(
            "compilation failed ({:?}, -O{}):\n{}",
            backend,
            opt_level,
            rendered.join("\n")
        );
    }
    let output = Command::new(&out)
        .output()
        .expect("failed to execute compiled test binary");
    let _ = std::fs::remove_file(&out);
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn b1_unhandled_fails_call_rejected_with_error_names() {
    let src = r#"
struct IoError {
    code: i64,
}

struct ParseError {
    line: i64,
}

fn load() -> i64 fails IoError | ParseError {
    42
}

fn main() {
    let _x = load()
}
"#;
    let diags = check_source(src).expect_err("expected B1 unhandled fails call to fail check");
    assert!(
        diags.iter().any(|d| d.code == "E0245"
            && d.message.contains("IoError")
            && d.message.contains("ParseError")),
        "expected E0245 naming IoError and ParseError, got: {:?}",
        diags
    );
}

#[test]
fn b1_unhandled_method_and_assoc_fails_calls_rejected() {
    let src = r#"
struct DbError {
    code: i64,
}

struct Client {
    id: i64,
}

impl Client {
    fn connect() -> Client fails DbError {
        Client { id: 1 }
    }

    fn query(&self) -> i64 fails DbError {
        self.id
    }
}

fn main() {
    let c = Client::connect()
    let _r = c.query()
}
"#;
    let diags = check_source(src).expect_err("expected unhandled method/assoc fails calls to fail");
    let e0245_count = diags
        .iter()
        .filter(|d| d.code == "E0245" && d.message.contains("DbError"))
        .count();
    assert!(
        e0245_count >= 1,
        "expected E0245 naming DbError for method/assoc fails call, got: {:?}",
        diags
    );
}

#[test]
fn b2_incompatible_fails_propagation_rejected() {
    let src = r#"
struct ErrA { code: i64 }
struct ErrB { code: i64 }

fn f_a() -> i64 fails ErrA { 1 }

fn f_b() -> i64 fails ErrB {
    f_a()?
}

fn main() {}
"#;
    let diags = check_source(src).expect_err("expected B2 incompatible fails propagation to fail");
    assert!(
        diags.iter().any(|d| d.code == "E0245"
            && d.message.contains("ErrA")
            && d.message.contains("ErrB")),
        "expected E0245 mismatch naming ErrA and ErrB, got: {:?}",
        diags
    );
}

#[test]
fn b3_incompatible_result_enum_tryop_rejected() {
    let src = r#"
enum Result<T, E> {
    Ok(T),
    Err(E),
}

struct ErrA { code: i64 }
struct ErrB { code: i64 }

fn make_a() -> Result<i64, ErrA> {
    Result::Err(ErrA { code: 1 })
}

fn caller_b() -> Result<i64, ErrB> {
    let x = make_a()?
    Result::Ok(x)
}

fn main() {}
"#;
    let diags = check_source(src).expect_err("expected B3 incompatible Result ? to fail");
    assert!(
        diags.iter().any(|d| d.code == "E0245"
            && d.message.contains("ErrA")
            && d.message.contains("ErrB")),
        "expected E0245 error payload mismatch naming ErrA and ErrB, got: {:?}",
        diags
    );
}

#[test]
fn b4_try_catch_type_mismatch_rejected() {
    let src = r#"
struct IoError { code: i64 }

fn read_val() -> i64 fails IoError { 10 }

fn main() -> i64 {
    let _x = try {
        read_val()?
    } catch (_e) {
        "not an int"
    }
    0
}
"#;
    let diags = check_source(src).expect_err("expected B4 try/catch type mismatch to fail");
    assert!(
        diags.iter().any(|d| d.code == "E0203"),
        "expected E0203 for try/catch type mismatch, got: {:?}",
        diags
    );
}

#[test]
fn b5_closure_cannot_propagate_to_enclosing_fails_or_try() {
    let src_in_fails = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr { 10 }

fn outer() -> i64 fails MyErr {
    let c = || -> i64 {
        fallible()?
    }
    c()
}

fn main() {}
"#;
    let diags1 = check_source(src_in_fails)
        .expect_err("expected B5 closure ? inside fails fn to be rejected");
    assert!(
        diags1.iter().any(|d| d.code == "E0245"),
        "expected E0245 for closure ? inside fails fn, got: {:?}",
        diags1
    );

    let src_in_try = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr { 10 }

fn outer() -> i64 {
    try {
        let c = || -> i64 {
            fallible()?
        }
        c()
    } catch (_e) {
        -1
    }
}

fn main() {}
"#;
    let diags2 =
        check_source(src_in_try).expect_err("expected B5 closure ? inside try block to be rejected");
    assert!(
        diags2.iter().any(|d| d.code == "E0245"),
        "expected E0245 for closure ? inside try block, got: {:?}",
        diags2
    );

    // A closure that handles its own error locally with try/catch IS valid.
    let src_local_try = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr { 10 }

fn outer() -> i64 {
    let c = || -> i64 {
        try {
            fallible()?
        } catch (_e) {
            -1
        }
    }
    c()
}

fn main() -> i64 {
    let _v = outer()
    0
}
"#;
    assert!(
        check_source(src_local_try).is_ok(),
        "expected closure with local try/catch to pass check"
    );
}

#[test]
fn try_catch_skips_catch_on_success_and_binds_concrete_error_on_failure() {
    let src = r#"
enum Res {
    Ok(i64),
    Err(IoError),
}

struct IoError {
    code: i64,
}

fn fetch(flag: i64) -> i64 fails IoError {
    if flag == 0 {
        return 100
    }
    if flag < 0 {
        let err_res = Res::Err(IoError { code: 404 })
        let _v = err_res?
        return 0
    }
    flag * 2
}

fn main() -> i64 {
    let ok_val = try {
        fetch(21)?
    } catch (e) {
        println_i64(9999)
        e.code
    }
    println_i64(ok_val)

    let early_ok = try {
        fetch(0)?
    } catch (e) {
        println_i64(8888)
        e.code
    }
    println_i64(early_ok)

    let err_val = try {
        fetch(-1)?
    } catch (e) {
        println_i64(e.code)
        -e.code
    }
    println_i64(err_val)
    0
}
"#;
    for backend in [Backend::C, Backend::Cranelift] {
        let (code, stdout) = compile_and_run(src, backend, 0);
        assert_eq!(code, 0, "backend={:?}", backend);
        assert_eq!(stdout, "42\n100\n404\n-404\n", "backend={:?}", backend);
    }
}

#[test]
fn multi_error_union_and_widening_and_nested_try_catch() {
    let src = r#"
enum ResA {
    Ok(i64),
    Err(ErrA),
}

enum ResB {
    Ok(i64),
    Err(ErrB),
}

enum ResC {
    Ok(i64),
    Err(ErrC),
}

struct ErrA { code: i64 }
struct ErrB { code: i64 }
struct ErrC { code: i64 }

fn step_a(x: i64) -> i64 fails ErrA {
    if x == 1 {
        let r = ResA::Err(ErrA { code: 11 })
        return r?
    }
    x + 10
}

fn step_b(x: i64) -> i64 fails ErrB {
    if x == 2 {
        let r = ResB::Err(ErrB { code: 22 })
        return r?
    }
    x + 20
}

fn step_c(x: i64) -> i64 fails ErrC {
    if x == 3 {
        let r = ResC::Err(ErrC { code: 33 })
        return r?
    }
    x + 30
}

fn combine_ab(x: i64) -> i64 fails ErrA | ErrB {
    let a = step_a(x)?
    let b = step_b(x)?
    a + b
}

fn combine_abc(x: i64) -> i64 fails ErrA | ErrB | ErrC {
    let ab = combine_ab(x)?
    let c = step_c(x)?
    ab + c
}

fn main() -> i64 {
    // 1. Success path through multi-error union widening
    let s = try {
        combine_abc(5)?
    } catch (_e) {
        -1
    }
    println_i64(s)

    // 2. ErrA path through widening
    let fa = try {
        combine_abc(1)?
    } catch (_e) {
        -10
    }
    println_i64(fa)

    // 3. ErrB path through widening
    let fb = try {
        combine_abc(2)?
    } catch (_e) {
        -20
    }
    println_i64(fb)

    // 4. ErrC path
    let fc = try {
        combine_abc(3)?
    } catch (_e) {
        -30
    }
    println_i64(fc)

    // 5. Nested try/catch where inner catch handles ErrA and re-propagates ErrB to outer catch
    let nested = try {
        let inner = try {
            step_a(1)?
        } catch (ea) {
            println_i64(ea.code)
            step_b(2)?
        }
        inner
    } catch (eb) {
        println_i64(eb.code)
        eb.code + 100
    }
    println_i64(nested)
    0
}
"#;
    // combine_abc(5): (5+10) + (5+20) + (5+30) = 15 + 25 + 35 = 75
    for backend in [Backend::C, Backend::Cranelift] {
        let (code, stdout) = compile_and_run(src, backend, 0);
        assert_eq!(code, 0, "backend={:?}", backend);
        assert_eq!(stdout, "75\n-10\n-20\n-30\n11\n22\n122\n", "backend={:?}", backend);
    }
}

#[test]
fn spawn_still_rejects_fails_worker_functions() {
    let src = r#"
struct WorkerErr { code: i64 }

fn bad_worker(x: i64) fails WorkerErr {
    let _y = x
}

fn main() {
    scope {
        spawn_scoped(bad_worker, 1)
    }
}
"#;
    let diags = check_source(src).expect_err("expected spawn_scoped to reject fails worker");
    assert!(
        diags.iter().any(|d| d.code == "E0226" && d.message.contains("WorkerErr")),
        "expected E0226 naming WorkerErr, got: {:?}",
        diags
    );
}

#[test]
fn a3_local_fnptr_fails_unhandled_rejected_and_handled_accepted() {
    let unhandled_src = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr {
    42
}

fn main() {
    let f = fallible
    let _x = f()
}
"#;
    let diags = check_source(unhandled_src)
        .expect_err("expected A3 unhandled local FnPtr fails call to fail check");
    assert!(
        diags
            .iter()
            .any(|d| d.code == "E0245" && d.message.contains("MyErr")),
        "expected E0245 naming MyErr for local FnPtr call, got: {:?}",
        diags
    );

    let handled_propagate_src = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr {
    42
}

fn caller() -> i64 fails MyErr {
    let f = fallible
    f()?
}

fn main() {
    let _v = try {
        let f = fallible
        f()?
    } catch (_e) {
        -1
    }
}
"#;
    check_source(handled_propagate_src)
        .expect("expected handled local FnPtr calls with ? and try/catch to pass");
}

#[test]
fn a4_callexpr_fnptr_fails_unhandled_control() {
    let src = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr {
    42
}

fn main() {
    let f = fallible
    let _x = (f)()
}
"#;
    let diags = check_source(src)
        .expect_err("expected A4 control (f)() unhandled fails call to fail check");
    assert!(
        diags
            .iter()
            .any(|d| d.code == "E0245" && d.message.contains("MyErr")),
        "expected E0245 naming MyErr for (f)() control call, got: {:?}",
        diags
    );
}

#[test]
fn a7_closure_param_fnptr_fails_unhandled_rejected_and_handled_accepted() {
    let unhandled_src = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr {
    42
}

fn main() {
    let f = fallible
    let run = |cb| {
        let _x = cb()
        0
    }
    let _r = run(f)
}
"#;
    let diags = check_source(unhandled_src)
        .expect_err("expected A7 unhandled closure-captured/param FnPtr fails call to fail check");
    assert!(
        diags.iter().any(|d| d.code == "E0245" || d.code == "E0226"),
        "expected E0245 or E0226 for closure param FnPtr fails call, got: {:?}",
        diags
    );

    let closure_local_unhandled_src = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr {
    42
}

fn main() {
    let c = || {
        let f = fallible
        f()
    }
    let _r = c()
}
"#;
    let diags_cap = check_source(closure_local_unhandled_src)
        .expect_err("expected local FnPtr fails call inside closure to fail check");
    assert!(
        diags_cap
            .iter()
            .any(|d| d.code == "E0245" && d.message.contains("MyErr")),
        "expected E0245 naming MyErr for FnPtr call in closure, got: {:?}",
        diags_cap
    );

    let handled_src = r#"
struct MyErr { code: i64 }

fn fallible() -> i64 fails MyErr {
    42
}

fn main() {
    let c = || -> i64 {
        let f = fallible
        try {
            f()?
        } catch (_e) {
            -1
        }
    }
    let _r = c()
}
"#;
    check_source(handled_src)
        .expect("expected closure handling local FnPtr fails call via try/catch to pass");
}

#[test]
fn a1_a2_a5_closure_return_type_mismatch_rejected_and_valid_closures_accepted() {
    // A1: mismatched closure return in typed let binding
    let a1_src = r#"
fn main() {
    let _f: fn(i64) -> i64 = |x| true
}
"#;
    let a1_diags = check_source(a1_src)
        .expect_err("expected A1 mismatched closure return in let binding to fail check");
    assert!(
        a1_diags.iter().any(|d| d.code == "E0203"),
        "expected E0203 for A1 closure return mismatch in let binding, got: {:?}",
        a1_diags
    );

    // A2: mismatched closure return in function call argument
    let a2_src = r#"
fn apply(f: fn(i64) -> i64, x: i64) -> i64 {
    f(x)
}

fn main() {
    let _r = apply(|x| true, 1)
}
"#;
    let a2_diags = check_source(a2_src)
        .expect_err("expected A2 mismatched closure return in call arg to fail check");
    assert!(
        a2_diags
            .iter()
            .any(|d| d.code == "E0203" || d.code == "E0226"),
        "expected E0203 or E0226 for A2 closure return mismatch, got: {:?}",
        a2_diags
    );

    // A5: unit-returning closure block where i64 is expected
    let a5_src = r#"
fn main() {
    let _f: fn(i64) -> i64 = |x| {
        let _y = x + 1
    }
}
"#;
    let a5_diags = check_source(a5_src)
        .expect_err("expected A5 unit-returning closure block to fail check");
    assert!(
        a5_diags.iter().any(|d| d.code == "E0203"),
        "expected E0203 for A5 unit-to-i64 closure return mismatch, got: {:?}",
        a5_diags
    );

    // Valid closures and diverging closure body must pass
    let valid_src = r#"
fn apply(f: fn(i64) -> i64, x: i64) -> i64 {
    f(x)
}

fn main() {
    let f: fn(i64) -> i64 = |x| x + 1
    let g: fn(i64) -> i64 = |x| {
        return x + 2
    }
    let _a = f(1)
    let _b = g(2)
    let _c = apply(|x| x * 3, 4)
}
"#;
    check_source(valid_src).expect("expected valid and diverging closures to pass check");
}
