use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_source, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
    ExecCommandExt,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_eff_test_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ))
}

fn execute_compiled_binary(bin: &Path) -> std::process::Output {
    Command::new(bin)
        .output_retry()
        .unwrap_or_else(|err| panic!("failed to execute compiled binary: {:?}", err))
}

fn compile_and_run(source: &str, backend: Backend) -> (i32, String) {
    let bin = temp_bin_path("run");
    let opts = CompileOptions {
        backend,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    let res = compile_source(source, &opts);
    if let Err(diags) = res {
        panic!(
            "compilation failed ({:?}):\n{}",
            backend,
            render_diagnostics("test.ichor", source, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    (code, stdout)
}

fn assert_check_fails_with(source: &str, expected_code: &str, label: &str) {
    let err = check_source(source).expect_err(&format!("{}: expected failure", label));
    assert!(
        err.iter().any(|d| d.code == expected_code),
        "{}: expected diagnostic {}, got:\n{}",
        label,
        expected_code,
        render_diagnostics("test.ichor", source, &err)
    );
}

fn assert_check_ok(source: &str, label: &str) {
    if let Err(diags) = check_source(source) {
        panic!(
            "{}: expected check_source to succeed, got:\n{}",
            label,
            render_diagnostics("test.ichor", source, &diags)
        );
    }
}

// =========================================================================
// Part 1: Soundness Probes (S1 - S6, generic effects, impl/trait, borrowck)
// =========================================================================

#[test]
fn s1_provide_rejects_unknown_effect_and_non_conforming_handler() {
    let unknown_eff = r#"
struct Dummy {}
fn main() {
    provide DoesNotExist = Dummy {} {
        let x: i64 = 1
    }
}
"#;
    assert_check_fails_with(unknown_eff, "E0502", "provide unknown effect");

    let non_conforming = r#"
effect Logger {
    fn log(code: i64)
}
struct FakeHandler {}
fn main() {
    provide Logger = FakeHandler {} {
        Logger::log(42)
    }
}
"#;
    assert_check_fails_with(non_conforming, "E0501", "provide non-conforming handler");

    let missing_op = r#"
effect Logger {
    fn info(code: i64)
    fn error(code: i64)
}
struct PartialLogger {}
impl Logger for PartialLogger {
    fn info(code: i64) {}
}
fn main() {}
"#;
    assert_check_fails_with(missing_op, "E0501", "impl Effect missing operation");

    let mismatched_sig = r#"
effect Clock {
    fn now() -> i64
}
struct BadClock {}
impl Clock for BadClock {
    fn now() -> bool { true }
}
fn main() {}
"#;
    assert_check_fails_with(mismatched_sig, "E0501", "impl Effect mismatched return type");
}

#[test]
fn s2_effect_op_arity_enforced() {
    let too_few = r#"
effect Math {
    fn add(a: i64, b: i64) -> i64
}
struct Calc {}
impl Math for Calc {
    fn add(a: i64, b: i64) -> i64 { a + b }
}
fn use_math() -> i64 needs Math {
    Math::add(1)
}
fn main() {}
"#;
    assert_check_fails_with(too_few, "E0225", "effect op too few args");

    let too_many = r#"
effect Math {
    fn add(a: i64, b: i64) -> i64
}
struct Calc {}
impl Math for Calc {
    fn add(a: i64, b: i64) -> i64 { a + b }
}
fn use_math() -> i64 needs Math {
    Math::add(1, 2, 3)
}
fn main() {}
"#;
    assert_check_fails_with(too_many, "E0225", "effect op too many args");
}

#[test]
fn s3_effectful_fn_and_closure_cannot_smuggle_into_pure_fn_ptr() {
    let smuggle_fn = r#"
effect Log {
    fn emit(x: i64)
}
fn effectful() needs Log {
    Log::emit(1)
}
fn run_pure(f: fn()) {
    f()
}
fn main() {
    run_pure(effectful)
}
"#;
    let err = check_source(smuggle_fn).expect_err("effectful fn passed to pure fn() must fail");
    assert!(
        !err.is_empty(),
        "expected diagnostic when passing effectful fn to pure fn()"
    );

    let smuggle_closure = r#"
effect Log {
    fn emit(x: i64)
}
struct MyLog {}
impl Log for MyLog {
    fn emit(x: i64) {}
}
fn run_pure(f: fn()) {
    f()
}
fn main() {
    provide Log = MyLog {} {
        let cb = || { Log::emit(7) }
        run_pure(cb)
    }
}
"#;
    let err = check_source(smuggle_closure)
        .expect_err("effectful closure passed to pure fn() must fail");
    assert!(
        !err.is_empty(),
        "expected diagnostic when passing effectful closure to pure fn()"
    );
}

#[test]
fn s4_generic_effect_state_typechecks_without_e0202() {
    let generic_effect = r#"
effect State<T> {
    fn get() -> T
    fn set(val: T)
}
struct Counter {
    val: i64
}
impl State<i64> for Counter {
    fn get(&self) -> i64 { self.val }
    fn set(&mut self, val: i64) { self.val = val }
}
fn bump() -> i64 needs State {
    let cur: i64 = State::get()
    State::set(cur + 1)
    let next: i64 = State::get()
    next
}
fn main() {
    let mut c = Counter { val: 10 }
    provide State = &mut c {
        let _x = bump()
    }
}
"#;
    assert_check_ok(generic_effect, "generic effect State<T>");
}

#[test]
fn s5_impl_and_trait_method_needs_enforced() {
    let impl_missing_needs = r#"
effect Audit {
    fn record(id: i64)
}
struct Service {
    id: i64
}
impl Service {
    fn save(&self) {
        Audit::record(self.id)
    }
}
fn main() {}
"#;
    assert_check_fails_with(
        impl_missing_needs,
        "E0500",
        "impl method calling effect without needs",
    );

    let caller_missing_needs = r#"
effect Audit {
    fn record(id: i64)
}
struct Service {
    id: i64
}
impl Service {
    fn save(&self) needs Audit {
        Audit::record(self.id)
    }
}
fn main() {
    let s = Service { id: 1 }
    s.save()
}
"#;
    assert_check_fails_with(
        caller_missing_needs,
        "E0500",
        "caller of impl method with needs lacks effect",
    );
}

#[test]
fn s6_spawn_scoped_and_spawn_detached_enforce_effects() {
    let scoped_missing = r#"
effect Log {
    fn emit(x: i64)
}
fn worker(arg: i64) needs Log {
    Log::emit(arg)
}
fn main() {
    scope {
        spawn_scoped(worker, 1)
    }
}
"#;
    assert_check_fails_with(
        scoped_missing,
        "E0500",
        "spawn_scoped without required effect",
    );

    let scoped_provided = r#"
effect Log {
    fn emit(x: i64)
}
struct MyLog {}
impl Log for MyLog {
    fn emit(x: i64) {}
}
fn worker(arg: i64) needs Log {
    Log::emit(arg)
}
fn main() {
    let l = MyLog {}
    provide Log = l {
        scope {
            spawn_scoped(worker, 1)
        }
    }
}
"#;
    assert_check_ok(scoped_provided, "spawn_scoped with required effect provided");

    let detached_effectful = r#"
effect Log {
    fn emit(x: i64)
}
struct MyLog {}
impl Log for MyLog {
    fn emit(x: i64) {}
}
fn worker(arg: i64) needs Log {
    Log::emit(arg)
}
fn main() {
    let l = MyLog {}
    provide Log = l {
        spawn_detached(worker, 1)
    }
}
"#;
    assert_check_fails_with(
        detached_effectful,
        "E0500",
        "spawn_detached with effectful worker",
    );
}

#[test]
fn borrowck_pins_provide_handler_borrow_across_body() {
    let mutate_borrowed_handler = r#"
effect Counter {
    fn inc() -> i64
}
struct MyCounter {
    val: i64
}
impl Counter for MyCounter {
    fn inc(&mut self) -> i64 {
        self.val = self.val + 1
        self.val
    }
}
fn main() {
    let mut c = MyCounter { val: 0 }
    provide Counter = &mut c {
        c.val = 99
        let _x = Counter::inc()
    }
}
"#;
    let err = check_source(mutate_borrowed_handler)
        .expect_err("mutating local borrowed by provide must fail borrowck");
    assert!(
        err.iter().any(|d| d.code.starts_with("E03")),
        "expected borrowck E03xx error, got:\n{}",
        render_diagnostics("test.ichor", mutate_borrowed_handler, &err)
    );
}

#[test]
fn effect_mono_recursion_depth_bounded() {
    // Chain of 35 effectful functions exceeds MAX_EFFECT_MONO_DEPTH (32)
    let mut src = String::from(
        r#"
effect E {
    fn ping() -> i64
}
struct H {}
impl E for H {
    fn ping() -> i64 { 1 }
}
"#,
    );
    for i in 0..35 {
        if i == 34 {
            src.push_str("fn f34() -> i64 needs E { E::ping() }\n");
        } else {
            src.push_str(&format!(
                "fn f{}() -> i64 needs E {{ f{}() }}\n",
                i,
                i + 1
            ));
        }
    }
    src.push_str(
        r#"
fn main() {
    let h = H {}
    provide E = h {
        let _x = f0()
    }
}
"#,
    );

    assert_check_fails_with(&src, "E0501", "excessive effect specialization depth");
}

// =========================================================================
// Part 2: Static Monomorphized Lowering, MIR Invariants & Multi-Backend Run
// =========================================================================

#[test]
fn mir_static_dispatch_zero_raw_effect_calls_and_zero_call_indirect() {
    let src = r#"
effect Counter {
    fn add(n: i64) -> i64
}
struct Acc {
    total: i64
}
impl Counter for Acc {
    fn add(&mut self, n: i64) -> i64 {
        self.total = self.total + n
        self.total
    }
}
fn step(n: i64) -> i64 needs Counter {
    Counter::add(n)
}
fn main() -> i64 {
    let mut a = Acc { total: 0 }
    provide Counter = &mut a {
        let _x = step(10)
        step(32)
    }
}
"#;
    let opts = CompileOptions {
        backend: Backend::C,
        emit: EmitKind::Mir,
        ..Default::default()
    };
    let output = compile_source(src, &opts)
        .expect("MIR emission must succeed")
        .emitted_text
        .expect("expected emitted MIR text");
    assert!(
        !output.contains("Counter::add"),
        "raw effect op callee `Counter::add` leaked into MIR:\n{}",
        output
    );
    assert!(
        !output.contains("CallIndirect"),
        "static provide must not emit CallIndirect in MIR:\n{}",
        output
    );
    assert!(
        output.contains("Acc__Counter__add"),
        "expected direct monomorphized call to Acc__Counter__add in MIR:\n{}",
        output
    );
}

#[test]
fn stateful_handler_and_nested_provide_execute_across_all_backends() {
    let src = r#"
effect Counter {
    fn add(n: i64) -> i64
    fn get() -> i64
}

struct Acc {
    total: i64
}

impl Counter for Acc {
    fn add(&mut self, n: i64) -> i64 {
        self.total = self.total + n
        self.total
    }
    fn get(&self) -> i64 {
        self.total
    }
}

struct ConstTen {}

impl Counter for ConstTen {
    fn add(&mut self, n: i64) -> i64 {
        10 + n
    }
    fn get(&self) -> i64 {
        10
    }
}

fn do_work(x: i64) -> i64 needs Counter {
    Counter::add(x)
}

fn main() -> i64 {
    let mut outer = Acc { total: 5 }
    provide Counter = &mut outer {
        let a = do_work(7)
        let inner_h = ConstTen {}
        let inner_res = provide Counter = inner_h {
            do_work(3)
        }
        let b = do_work(10)
        // a = 12, inner_res = 13, b = 22 => 12 + 13 + 22 = 47
        let sum = a + inner_res + b
        if sum == 47 {
            0
        } else {
            sum
        }
    }
}
"#;

    for backend in [Backend::Native, Backend::Cranelift, Backend::Llvm, Backend::C] {
        let (code, stdout) = compile_and_run(src, backend);
        assert_eq!(
            code, 0,
            "backend {:?} returned unexpected exit code {} (stdout: {})",
            backend, code, stdout
        );
    }
}

#[test]
fn fails_needs_provide_spec_fixture_builds_and_runs() {
    let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/conformance/spec/pass/06_errors_and_effects/fails_needs_provide.ichor");
    let src = std::fs::read_to_string(&fixture).expect("read fails_needs_provide.ichor");

    for backend in [Backend::Cranelift, Backend::Llvm, Backend::C] {
        let (code, stdout) = compile_and_run(&src, backend);
        assert_eq!(
            code, 0,
            "fails_needs_provide.ichor failed on {:?} with exit code {} (stdout: {})",
            backend, code, stdout
        );
    }
}

#[test]
fn a4_spawn_scoped_validates_sync_readonly_effects_and_runs_worker() {
    // 1. &mut self handler rejected with E0606
    let mut_handler = r#"
effect Counter {
    fn inc() -> i64
}
struct MyCounter {
    n: i64,
}
impl Counter for MyCounter {
    fn inc(&mut self) -> i64 {
        self.n = self.n + 1;
        self.n
    }
}
fn worker(x: i64) needs Counter {
    let _ = x;
    let _ = Counter::inc();
}
fn main() {
    let mut c = MyCounter { n: 0 };
    provide Counter = c {
        scope {
            spawn_scoped(worker, 1);
        }
    }
}
"#;
    assert_check_fails_with(
        mut_handler,
        "E0606",
        "spawn_scoped with &mut self effect handler",
    );

    // 2. !Sync handler rejected with E0602
    let non_sync_handler = r#"
effect Config {
    fn get() -> i64
}
struct BadConfig {
    val: i64,
}
impl !Sync for BadConfig {}
impl Config for BadConfig {
    fn get(&self) -> i64 {
        self.val
    }
}
fn worker(x: i64) needs Config {
    let _ = x;
    let _ = Config::get();
}
fn main() {
    let cfg = BadConfig { val: 40 };
    provide Config = cfg {
        scope {
            spawn_scoped(worker, 2);
        }
    }
}
"#;
    assert_check_fails_with(
        non_sync_handler,
        "E0602",
        "spawn_scoped with !Sync effect handler",
    );

    // 3. Valid Sync read-only handler emits specialized worker in MIR and executes cleanly
    let sync_readonly = r#"
effect Config {
    fn get() -> i64
}
struct MyConfig {
    val: i64,
}
impl Config for MyConfig {
    fn get(&self) -> i64 {
        self.val
    }
}
fn worker(x: i64) needs Config {
    let v = Config::get();
    println_i64(v + x);
}
fn main() -> i64 {
    let cfg = MyConfig { val: 40 };
    provide Config = cfg {
        scope {
            spawn_scoped(worker, 2);
        }
    }
    0
}
"#;
    assert_check_ok(
        sync_readonly,
        "spawn_scoped with Sync read-only effect handler",
    );

    let mir_opts = CompileOptions {
        emit: EmitKind::Mir,
        ..CompileOptions::default()
    };
    let mir_res = compile_source(sync_readonly, &mir_opts)
        .expect("MIR emission for Sync read-only spawn_scoped worker must succeed");
    let mir_text = mir_res.emitted_text.unwrap_or_default();
    assert!(
        mir_text.contains("fn worker__eff__Config_MyConfig("),
        "expected specialized worker in MIR output, got:\n{}",
        mir_text
    );
    assert!(
        mir_text.contains("sync_scope_spawn_typed::worker__eff__Config_MyConfig"),
        "expected specialized sync_scope_spawn_typed call in MIR output, got:\n{}",
        mir_text
    );

    for backend in [Backend::C, Backend::Llvm] {
        let (code, stdout) = compile_and_run(sync_readonly, backend);
        assert_eq!(
            code, 0,
            "Sync read-only spawn_scoped effect worker failed on {:?} (stdout: {})",
            backend, stdout
        );
        assert_eq!(
            stdout.trim(),
            "42",
            "unexpected output from Sync read-only spawn_scoped worker on {:?}",
            backend
        );
    }
}

