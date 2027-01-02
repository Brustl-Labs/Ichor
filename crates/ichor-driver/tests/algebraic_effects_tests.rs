mod common;

use std::path::PathBuf;

use ichor_driver::{
    check_source, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
};

fn compile_and_run(source: &str, backend: Backend) -> (i32, String) {
    common::compile_and_run(source, backend, 0)
}

fn assert_check_fails_with(source: &str, expected_code: &str, label: &str) -> String {
    let err = check_source(source).expect_err(&format!("{}: expected failure", label));
    let rendered = render_diagnostics("test.ichor", source, &err);
    assert!(
        err.iter().any(|d| d.code == expected_code),
        "{}: expected diagnostic {}, got:\n{}",
        label,
        expected_code,
        rendered
    );
    rendered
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

#[test]
fn a3_immutable_ref_handler_mutated_in_safe_code_rejected() {
    let immutable_ref_mut_handler = r#"
effect Counter {
    fn inc()
    fn get() -> i64
}
struct BoxCounter {
    val: i64,
}
impl Counter for BoxCounter {
    fn inc(&mut self) {
        self.val = self.val + 1;
    }
    fn get(&self) -> i64 {
        self.val
    }
}
fn main() {
    let counter = BoxCounter { val: 10 };
    provide Counter = &counter {
        Counter::inc();
        Counter::inc();
    }
}
"#;
    assert_check_fails_with(
        immutable_ref_mut_handler,
        "E0501",
        "A3 immutable &counter provided for &mut self Counter handler",
    );

    // Valid: &mut counter and owned counter both pass and execute cleanly
    let valid_mut_and_owned = r#"
effect Counter {
    fn inc()
    fn get() -> i64
}
struct BoxCounter {
    val: i64,
}
impl Counter for BoxCounter {
    fn inc(&mut self) {
        self.val = self.val + 1;
    }
    fn get(&self) -> i64 {
        self.val
    }
}
fn bump_twice() -> i64 needs Counter {
    Counter::inc();
    Counter::inc();
    Counter::get()
}
fn main() -> i64 {
    let mut c1 = BoxCounter { val: 10 };
    let r1 = provide Counter = &mut c1 {
        bump_twice()
    };
    let c2 = BoxCounter { val: 20 };
    let r2 = provide Counter = c2 {
        bump_twice()
    };
    println_i64(r1 + r2 + c1.val);
    0
}
"#;
    assert_check_ok(valid_mut_and_owned, "valid &mut and owned Counter handlers");
    let (code, stdout) = compile_and_run(valid_mut_and_owned, Backend::C);
    assert_eq!(code, 0, "valid &mut/owned handler execution failed: {}", stdout);
    assert_eq!(stdout.trim(), "46");
}

#[test]
fn a2_generic_effect_type_confusion_rejected() {
    let assign_to_str = r#"
effect State<T> {
    fn get() -> T
    fn set(val: T)
}
struct IntState {
    val: i64,
}
impl State<i64> for IntState {
    fn get(&self) -> i64 {
        self.val
    }
    fn set(&mut self, val: i64) {
        self.val = val;
    }
}
fn main() {
    let mut st = IntState { val: 42 };
    provide State = &mut st {
        let _s: str = State::get();
    }
}
"#;
    assert_check_fails_with(assign_to_str, "E0205", "A2 State<i64>::get() assigned to str");

    let assign_to_mut_ptr = r#"
effect State<T> {
    fn get() -> T
    fn set(val: T)
}
struct IntState {
    val: i64,
}
impl State<i64> for IntState {
    fn get(&self) -> i64 {
        self.val
    }
    fn set(&mut self, val: i64) {
        self.val = val;
    }
}
fn main() {
    let mut st = IntState { val: 42 };
    provide State = &mut st {
        let _p: *mut i64 = State::get();
    }
}
"#;
    assert_check_fails_with(
        assign_to_mut_ptr,
        "E0205",
        "A2 State<i64>::get() assigned to *mut i64",
    );

    let indirect_needs_confusion = r#"
effect State<T> {
    fn get() -> T
    fn set(val: T)
}
struct IntState {
    val: i64,
}
impl State<i64> for IntState {
    fn get(&self) -> i64 {
        self.val
    }
    fn set(&mut self, val: i64) {
        self.val = val;
    }
}
fn read_as_str() -> str needs State {
    let s: str = State::get();
    s
}
fn main() {
    let mut st = IntState { val: 42 };
    provide State = &mut st {
        let _ = read_as_str();
    }
}
"#;
    assert_check_fails_with(
        indirect_needs_confusion,
        "E0226",
        "A2 indirect needs State used as str under State<i64> handler",
    );
}

#[test]
fn a1_handler_method_needs_enforced_and_valid_outer_provide_runs() {
    let missing_handler_needs = r#"
effect Clock {
    fn now() -> i64
}
effect Logger {
    fn log(code: i64)
}
struct BadLogger {}
impl Logger for BadLogger {
    fn log(&self, _code: i64) needs Clock {
        let _ = Clock::now();
    }
}
fn main() {
    let lg = BadLogger {};
    provide Logger = lg {
        Logger::log(42);
    }
}
"#;
    assert_check_fails_with(
        missing_handler_needs,
        "E0500",
        "A1 handler method needs Clock missing from enclosing scope",
    );

    // Valid: Clock provided by outer provide, and Logger called through a helper `fn do_log() needs Logger`
    let valid_outer_provide = r#"
effect Clock {
    fn now() -> i64
}
effect Logger {
    fn log(code: i64) -> i64
}
struct FixedClock {
    base: i64,
}
impl Clock for FixedClock {
    fn now(&self) -> i64 {
        self.base
    }
}
struct StampLogger {
    offset: i64,
}
impl Logger for StampLogger {
    fn log(&self, code: i64) -> i64 needs Clock {
        Clock::now() + self.offset + code
    }
}
fn do_log(x: i64) -> i64 needs Logger {
    Logger::log(x)
}
fn main() -> i64 {
    let clk = FixedClock { base: 100 };
    let lg = StampLogger { offset: 5 };
    provide Clock = &clk {
        provide Logger = &lg {
            let v1 = Logger::log(10);
            let v2 = do_log(20);
            println_i64(v1 + v2);
        }
    }
    0
}
"#;
    assert_check_ok(
        valid_outer_provide,
        "valid effectful handler with outer provide",
    );
    for backend in [Backend::C, Backend::Cranelift] {
        let (code, stdout) = compile_and_run(valid_outer_provide, backend);
        assert_eq!(
            code, 0,
            "valid outer provide effectful handler failed on {:?}: {}",
            backend, stdout
        );
        assert_eq!(
            stdout.trim(),
            "240",
            "unexpected output from valid outer provide on {:?}",
            backend
        );
    }

    // Valid: Clock provided as an earlier binding in the same `provide` block
    let valid_same_provide = r#"
effect Clock {
    fn now() -> i64
}
effect Logger {
    fn log(code: i64) -> i64
}
struct FixedClock {
    base: i64,
}
impl Clock for FixedClock {
    fn now(&self) -> i64 {
        self.base
    }
}
struct StampLogger {}
impl Logger for StampLogger {
    fn log(&self, code: i64) -> i64 needs Clock {
        Clock::now() + code
    }
}
fn main() -> i64 {
    let clk = FixedClock { base: 30 };
    let lg = StampLogger {};
    provide Clock = &clk, Logger = lg {
        println_i64(Logger::log(12));
    }
    0
}
"#;
    assert_check_ok(
        valid_same_provide,
        "valid effectful handler satisfied by earlier binding in same provide",
    );
    let (code, stdout) = compile_and_run(valid_same_provide, Backend::C);
    assert_eq!(code, 0, "same-provide handler failed: {}", stdout);
    assert_eq!(stdout.trim(), "42");
}

#[test]
fn a6_async_fn_needs_escape_provide_rejected() {
    let escape_and_await = r#"
effect Logger {
    fn log(code: i64)
}
struct ConsoleLogger {}
impl Logger for ConsoleLogger {
    fn log(&self, _code: i64) {}
}
async fn log_later() -> i64 needs Logger {
    Logger::log(42);
    1
}
async fn caller() -> i64 {
    let lg = ConsoleLogger {};
    let fut = provide Logger = lg {
        log_later()
    };
    fut.await
}
fn main() {
    let _ = block_on(caller());
}
"#;
    assert_check_fails_with(
        escape_and_await,
        "E0500",
        "A6 async fn needing Logger escapes provide and is awaited outside",
    );

    let escape_and_block_on = r#"
effect Logger {
    fn log(code: i64)
}
struct ConsoleLogger {}
impl Logger for ConsoleLogger {
    fn log(&self, _code: i64) {}
}
async fn log_later() -> i64 needs Logger {
    Logger::log(42);
    1
}
fn main() {
    let lg = ConsoleLogger {};
    let fut = provide Logger = lg {
        log_later()
    };
    let _ = block_on(fut);
}
"#;
    assert_check_fails_with(
        escape_and_block_on,
        "E0500",
        "A6 async fn needing Logger escapes provide into block_on",
    );

    let escape_without_await = r#"
effect Logger {
    fn log(code: i64)
}
struct ConsoleLogger {}
impl Logger for ConsoleLogger {
    fn log(&self, _code: i64) {}
}
async fn log_later() -> i64 needs Logger {
    Logger::log(42);
    1
}
fn main() {
    let lg = ConsoleLogger {};
    let _fut = provide Logger = lg {
        log_later()
    };
}
"#;
    assert_check_fails_with(
        escape_without_await,
        "E0500",
        "A6 async fn needing Logger escapes provide even without awaiting",
    );

    let awaited_inside_provide = r#"
effect Logger {
    fn log(code: i64)
}
struct ConsoleLogger {}
impl Logger for ConsoleLogger {
    fn log(&self, _code: i64) {}
}
async fn log_later() -> i64 needs Logger {
    Logger::log(42);
    1
}
async fn caller() -> i64 {
    let lg = ConsoleLogger {};
    provide Logger = lg {
        log_later().await
    }
}
fn main() {
    let _ = block_on(caller());
}
"#;
    assert_check_ok(
        awaited_inside_provide,
        "async fn needing Logger awaited inside provide is valid",
    );
}

#[test]
fn b1_b2_effect_impl_unsafe_handler_for_safe_op_rejected_e0501() {
    // B1: unsafe fn handler for safe effect op
    let b1 = r#"
effect Reader {
    fn read(x: i64) -> i64
}
struct BadReader {}
impl Reader for BadReader {
    // SAFETY-REVIEW: negative test fixture verifying E0501 rejects unsafe fn for safe op.
    unsafe fn read(&self, x: i64) -> i64 {
        x + 1
    }
}
fn main() {
    let r = BadReader {};
    provide Reader = r {
        let _ = Reader::read(1);
    }
}
"#;
    assert_check_fails_with(
        b1,
        "E0501",
        // SAFETY-REVIEW: test assertion label referencing E0501 rejection of unsafe fn handler.
        "B1 unsafe fn handler implementing safe effect op must emit E0501",
    );

    // B2: unsafe fn handler performing raw pointer dereference for safe effect op
    let b2 = r#"
effect MemRead {
    fn load(ptr: *const i64) -> i64
}
struct RawMemReader {}
impl MemRead for RawMemReader {
    // SAFETY-REVIEW: negative test fixture verifying E0501 rejects unsafe raw deref handler for safe op.
    unsafe fn load(&self, ptr: *const i64) -> i64 {
        *ptr
    }
}
fn main() {
    let x: i64 = 7;
    let p: *const i64 = &x as *const i64;
    let r = RawMemReader {};
    provide MemRead = r {
        let _ = MemRead::load(p);
    }
}
"#;
    assert_check_fails_with(
        b2,
        "E0501",
        // SAFETY-REVIEW: test assertion label referencing E0501 rejection of unsafe fn handler.
        "B2 unsafe fn handler dereferencing raw pointer for safe op must emit E0501",
    );

    // Safe fn handler implementing an unsafe fn effect op is accepted,
    // while calling the unsafe effect op outside an unsafe block still emits E0402.
    let safe_impl_for_unsafe_op_safe_call = r#"
effect LowLevel {
    // SAFETY-REVIEW: test fixture for safe-for-unsafe effect handler subtyping.
    unsafe fn poke(x: i64) -> i64
}
struct SafeHandler {}
impl LowLevel for SafeHandler {
    fn poke(&self, x: i64) -> i64 {
        x + 1
    }
}
fn main() {
    let h = SafeHandler {};
    provide LowLevel = h {
        let _ = LowLevel::poke(41);
    }
}
"#;
    assert_check_fails_with(
        safe_impl_for_unsafe_op_safe_call,
        "E0402",
        "safe call to unsafe effect op backed by safe handler must still emit E0402",
    );

    let safe_impl_for_unsafe_op_unsafe_call = r#"
effect LowLevel {
    // SAFETY-REVIEW: test fixture for safe-for-unsafe effect handler subtyping.
    unsafe fn poke(x: i64) -> i64
}
struct SafeHandler {}
impl LowLevel for SafeHandler {
    fn poke(&self, x: i64) -> i64 {
        x + 1
    }
}
fn main() {
    let h = SafeHandler {};
    provide LowLevel = h {
        // SAFETY-REVIEW: test fixture verifying safe handler satisfies unsafe effect op contract.
        let _ = unsafe { LowLevel::poke(41) };
    }
}
"#;
    assert_check_ok(
        safe_impl_for_unsafe_op_unsafe_call,
        "safe fn handler for unsafe effect op is valid when called inside unsafe",
    );
}

#[test]
fn b4_b5_b6_spawn_scoped_transitive_closure_and_cycles() {
    // B4: Sync &self Outer forwards to &mut self Inner -> E0606 with Outer -> Inner note
    let b4 = r#"
effect Inner {
    fn inc() -> i64
}
effect Outer {
    fn bump() -> i64
}
struct InnerMut {
    n: i64,
}
impl Inner for InnerMut {
    fn inc(&mut self) -> i64 {
        self.n = self.n + 1;
        self.n
    }
}
struct OuterFwd {}
impl Outer for OuterFwd {
    fn bump(&self) -> i64 needs Inner {
        Inner::inc()
    }
}
fn worker(x: i64) needs Outer {
    let _ = x;
    let _ = Outer::bump();
}
fn main() {
    let mut inner = InnerMut { n: 0 };
    let outer = OuterFwd {};
    provide Inner = inner {
        provide Outer = outer {
            scope {
                spawn_scoped(worker, 1);
                spawn_scoped(worker, 2);
            }
        }
    }
}
"#;
    let b4_stderr = assert_check_fails_with(
        b4,
        "E0606",
        "B4 spawn_scoped transitive &mut self handler must emit E0606",
    );
    assert!(
        b4_stderr.contains("Outer -> Inner"),
        "expected `Outer -> Inner` in B4 diagnostic, got:\n{}",
        b4_stderr
    );

    // B5: Sync &self Outer forwards to !Sync Inner -> E0602 with Outer -> Inner note
    let b5 = r#"
effect Inner {
    fn get() -> i64
}
effect Outer {
    fn read() -> i64
}
struct NonSyncInner {
    v: i64,
}
impl !Sync for NonSyncInner {}
impl Inner for NonSyncInner {
    fn get(&self) -> i64 {
        self.v
    }
}
struct OuterFwd {}
impl Outer for OuterFwd {
    fn read(&self) -> i64 needs Inner {
        Inner::get()
    }
}
fn worker(x: i64) needs Outer {
    let _ = x;
    let _ = Outer::read();
}
fn main() {
    let inner = NonSyncInner { v: 10 };
    let outer = OuterFwd {};
    provide Inner = inner {
        provide Outer = outer {
            scope {
                spawn_scoped(worker, 1);
            }
        }
    }
}
"#;
    let b5_stderr = assert_check_fails_with(
        b5,
        "E0602",
        "B5 spawn_scoped transitive !Sync handler must emit E0602",
    );
    assert!(
        b5_stderr.contains("Outer -> Inner"),
        "expected `Outer -> Inner` in B5 diagnostic, got:\n{}",
        b5_stderr
    );

    // B6: Sync &self Outer forwards to abstract (from_needs) Inner -> E0602 with Outer -> Inner note
    let b6 = r#"
effect Inner {
    fn get() -> i64
}
effect Outer {
    fn read() -> i64
}
struct OuterFwd {}
impl Outer for OuterFwd {
    fn read(&self) -> i64 needs Inner {
        Inner::get()
    }
}
fn worker(x: i64) needs Outer {
    let _ = x;
    let _ = Outer::read();
}
fn run_scoped() needs Inner {
    let outer = OuterFwd {};
    provide Outer = outer {
        scope {
            spawn_scoped(worker, 1);
        }
    }
}
fn main() {
    let _ = 0;
}
"#;
    let b6_stderr = assert_check_fails_with(
        b6,
        "E0602",
        "B6 spawn_scoped transitive abstract needs effect must emit E0602",
    );
    assert!(
        b6_stderr.contains("Outer -> Inner"),
        "expected `Outer -> Inner` in B6 diagnostic, got:\n{}",
        b6_stderr
    );

    // 3-hop forwarding chain ending in &mut self handler -> E0606
    let three_hop = r#"
effect Leaf {
    fn inc() -> i64
}
effect Hop3 {
    fn f() -> i64
}
effect Hop2 {
    fn f() -> i64
}
effect Hop1 {
    fn f() -> i64
}
struct LeafMut {
    n: i64,
}
impl Leaf for LeafMut {
    fn inc(&mut self) -> i64 {
        self.n = self.n + 1;
        self.n
    }
}
struct H3 {}
impl Hop3 for H3 {
    fn f(&self) -> i64 needs Leaf { Leaf::inc() }
}
struct H2 {}
impl Hop2 for H2 {
    fn f(&self) -> i64 needs Hop3 { Hop3::f() }
}
struct H1 {}
impl Hop1 for H1 {
    fn f(&self) -> i64 needs Hop2 { Hop2::f() }
}
fn worker(x: i64) needs Hop1 {
    let _ = x;
    let _ = Hop1::f();
}
fn main() {
    let mut leaf = LeafMut { n: 0 };
    let h3 = H3 {};
    let h2 = H2 {};
    let h1 = H1 {};
    provide Leaf = leaf {
        provide Hop3 = h3 {
            provide Hop2 = h2 {
                provide Hop1 = h1 {
                    scope {
                        spawn_scoped(worker, 1);
                    }
                }
            }
        }
    }
}
"#;
    let hop_stderr = assert_check_fails_with(
        three_hop,
        "E0606",
        "3-hop forwarding chain ending in &mut self handler must emit E0606",
    );
    assert!(
        hop_stderr.contains("Hop1 -> Hop2 -> Hop3 -> Leaf"),
        "expected `Hop1 -> Hop2 -> Hop3 -> Leaf` in diagnostic, got:\n{}",
        hop_stderr
    );

    // Mutually recursive handler needs graph (CycleA <-> CycleB) terminates cleanly
    let cyclic_valid = r#"
effect CycleA {
    fn step(n: i64) -> i64
}
effect CycleB {
    fn step(n: i64) -> i64
}
struct BaseB {}
impl CycleB for BaseB {
    fn step(&self, n: i64) -> i64 {
        n
    }
}
struct HA {}
impl CycleA for HA {
    fn step(&self, n: i64) -> i64 needs CycleB {
        if n <= 0 { 0 } else { CycleB::step(n - 1) }
    }
}
struct HB {}
impl CycleB for HB {
    fn step(&self, n: i64) -> i64 needs CycleA {
        if n <= 0 { 0 } else { CycleA::step(n - 1) }
    }
}
fn worker(x: i64) needs CycleA {
    let _ = CycleA::step(x);
}
fn main() {
    let base_b = BaseB {};
    let ha = HA {};
    let hb = HB {};
    provide CycleB = base_b {
        provide CycleA = ha {
            provide CycleB = hb {
                scope {
                    spawn_scoped(worker, 1);
                }
            }
        }
    }
}
"#;
    assert_check_ok(
        cyclic_valid,
        "mutually recursive Sync &self handler needs graph terminates cleanly",
    );
}

#[test]
fn effect_specialized_async_block_on_nested_await_let_and_two_handlers() {
    let source = r#"
effect Counter {
    fn bump(n: i64) -> i64
}

struct AddHandler {
    total: i64,
}

impl Counter for AddHandler {
    fn bump(&mut self, n: i64) -> i64 {
        self.total = self.total + n
        self.total
    }
}

struct ScaleHandler {
    factor: i64,
}

impl Counter for ScaleHandler {
    fn bump(&self, n: i64) -> i64 {
        n * self.factor
    }
}

async fn leaf(x: i64) -> i64 needs Counter {
    await yield_now()
    Counter::bump(x)
}

async fn nested(a: i64, b: i64) -> i64 needs Counter {
    let first = await leaf(a)
    let second_fut = leaf(b)
    let second = await second_fut
    first + second
}

fn main() {
    let mut adder = AddHandler { total: 10 }
    let r1 = provide Counter = &mut adder {
        let direct = block_on(leaf(5))
        let f = nested(2, 3)
        let chained = block_on(f)
        direct + chained
    }

    let scaler = ScaleHandler { factor: 4 }
    let r2 = provide Counter = scaler {
        block_on(nested(3, 5))
    }

    print_i64(r1)
    print_str(" ")
    print_i64(adder.total)
    print_str(" ")
    print_i64(r2)
}
"#;

    // adder:
    //   leaf(5): total = 15, returns 15
    //   nested(2, 3): leaf(2) -> total = 17 (17), leaf(3) -> total = 20 (20), returns 37
    //   r1 = 15 + 37 = 52, adder.total = 20
    // scaler (factor 4):
    //   nested(3, 5): leaf(3) -> 12, leaf(5) -> 20, r2 = 32
    let expected = "52 20 32";

    for backend in [Backend::C, Backend::Llvm] {
        for opt_level in [0, 2] {
            let (code, stdout) = common::compile_and_run(source, backend, opt_level);
            assert_eq!(
                code, 0,
                "backend {:?} opt={} exited with {}",
                backend, opt_level, code
            );
            assert_eq!(
                stdout, expected,
                "backend {:?} opt={} stdout mismatch",
                backend, opt_level
            );
        }
    }
}

#[test]
fn effect_specialized_async_spawn_scoped() {
    let source = r#"
effect Multiplier {
    fn mul(x: i64) -> i64
}

struct TimesThree {}

impl Multiplier for TimesThree {
    fn mul(&self, x: i64) -> i64 {
        x * 3
    }
}

async fn async_worker(x: i64) needs Multiplier {
    await yield_now()
    let v = Multiplier::mul(x)
    print_i64(v)
}

fn main() {
    let h = TimesThree {}
    provide Multiplier = h {
        scope {
            spawn_scoped(async_worker, 14)
        }
    }
}
"#;

    for backend in [Backend::C, Backend::Llvm] {
        let (code, stdout) = compile_and_run(source, backend);
        assert_eq!(code, 0, "backend {:?} exited with {}", backend, code);
        assert_eq!(stdout, "42", "backend {:?} stdout mismatch", backend);
    }
}



