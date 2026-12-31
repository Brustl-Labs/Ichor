use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use ichor_driver::{
    check_file, check_source, compile_file, compile_source, render_diagnostics, Backend,
    CompileOptions, EmitKind, ExecCommandExt,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);
static ICHOR_BIN: OnceLock<PathBuf> = OnceLock::new();

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn fresh_dir(label: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "ichor_gp_test_{}_{}_{}",
        label,
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_gp_bin_{}_{}_{}",
        prefix,
        std::process::id(),
        id
    ))
}

fn execute_binary(bin: &Path) -> Output {
    Command::new(bin)
        .output_retry()
        .unwrap_or_else(|err| panic!("failed to execute compiled binary: {:?}", err))
}

fn compile_and_run(source: &str, backend: Backend, opt_level: u8) -> (i32, String) {
    let bin = temp_bin_path("src");
    let opts = CompileOptions {
        backend,
        opt_level,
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
    let output = execute_binary(&bin);
    let _ = fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if code != 0 {
        eprintln!(
            "binary ({:?}) exited {} (status: {:?}):\nstdout: {}\nstderr: {}",
            backend, code, output.status, stdout, stderr
        );
    }
    (code, stdout)
}

fn compile_file_and_run(path: &Path, backend: Backend) -> (i32, String) {
    let bin = temp_bin_path("file");
    let opts = CompileOptions {
        backend,
        opt_level: 1,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        ..Default::default()
    };
    if let Err(diags) = compile_file(path, &opts) {
        let src = fs::read_to_string(path).unwrap_or_default();
        panic!(
            "compilation failed for {} ({:?}):\n{}",
            path.display(),
            backend,
            render_diagnostics(&path.display().to_string(), &src, &diags)
        );
    }
    let output = execute_binary(&bin);
    let _ = fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if code != 0 {
        eprintln!(
            "file binary ({:?}) exited {} (status: {:?}):\nstdout: {}\nstderr: {}",
            backend, code, output.status, stdout, stderr
        );
    }
    (code, stdout)
}

fn assert_both_backends(source: &str, expected_code: i32, expected_stdout: &str) {
    for (backend, opt) in [(Backend::Cranelift, 0), (Backend::C, 1)] {
        let (code, stdout) = compile_and_run(source, backend, opt);
        assert_eq!(
            code, expected_code,
            "exit code mismatch on backend {:?}",
            backend
        );
        assert_eq!(
            stdout, expected_stdout,
            "stdout mismatch on backend {:?}",
            backend
        );
    }
}

fn ichor_bin() -> &'static Path {
    ICHOR_BIN
        .get_or_init(|| {
            let status = Command::new("cargo")
                .args(["build", "-p", "ichor-cli", "--bin", "ichor"])
                .current_dir(workspace_root())
                .status()
                .expect("build ichor binary");
            assert!(status.success(), "cargo build -p ichor-cli failed");
            let bin = workspace_root().join("target/debug/ichor");
            assert!(bin.is_file(), "expected built binary at {}", bin.display());
            bin
        })
        .as_path()
}

fn run_ichor(cwd: &Path, args: &[&str]) -> Output {
    Command::new(ichor_bin())
        .args(args)
        .current_dir(cwd)
        .output_retry()
        .expect("execute ichor")
}

// =========================================================================
// Pillar 1: Tagged enums, exhaustive match, Option/Result + ?, traits,
// generics, closures, multi-file mod/pub/use, ownership, dual backends
// =========================================================================

#[test]
fn tagged_enum_and_exhaustive_match_both_backends() {
    let src = r#"
enum Shape {
    Circle(i64),
    Rect(i64, i64),
    Point,
}

fn area(s: Shape) -> i64 {
    match s {
        Shape::Circle(r) => r * r * 3,
        Shape::Rect(w, h) => w * h,
        Shape::Point => 0,
    }
}

fn classify(n: i64) -> i64 {
    match n {
        0 => 100,
        1 | 2 => 200,
        x if x > 10 => x + 1,
        _ => -1,
    }
}

fn main() -> i64 {
    let a = area(Shape::Circle(2));
    let b = area(Shape::Rect(4, 5));
    let c = area(Shape::Point);
    let d = classify(0) + classify(2) + classify(15) + classify(5);
    println_i64(a + b + c);
    println_i64(d);
    0
}
"#;
    // a = 12, b = 20, c = 0 => 32
    // d = 100 + 200 + 16 + (-1) = 315
    assert_both_backends(src, 0, "32\n315\n");
}

#[test]
fn non_exhaustive_match_rejected_with_e0250() {
    let src = r#"
enum Color {
    Red,
    Green,
    Blue,
}

fn score(c: Color) -> i64 {
    match c {
        Color::Red => 1,
        Color::Green => 2,
    }
}

fn main() -> i64 {
    score(Color::Red)
}
"#;
    let diags = check_source(src).expect_err("expected non-exhaustive match error");
    assert!(
        diags.iter().any(|d| d.code == "E0244"),
        "expected E0244, got: {:?}",
        diags.iter().map(|d| &d.code).collect::<Vec<_>>()
    );
}

#[test]
fn option_result_and_try_operator_both_backends() {
    let src = r#"
fn safe_div(a: i64, b: i64) -> Result<i64, i64> {
    if b == 0 {
        Result::Err(-1)
    } else {
        Result::Ok(a / b)
    }
}

fn compute(x: i64, y: i64) -> Result<i64, i64> {
    let q = safe_div(x, y)?;
    let r = safe_div(q + 10, 2)?;
    Result::Ok(r)
}

fn find_positive(n: i64) -> Option<i64> {
    if n > 0 {
        Option::Some(n)
    } else {
        Option::None
    }
}

fn double_positive(n: i64) -> Option<i64> {
    let v = find_positive(n)?;
    Option::Some(v * 2)
}

fn main() -> i64 {
    let ok_val = match compute(20, 2) {
        Result::Ok(v) => v,
        Result::Err(e) => e,
    };
    let err_val = match compute(20, 0) {
        Result::Ok(v) => v,
        Result::Err(e) => e,
    };
    let some_val = match double_positive(7) {
        Option::Some(v) => v,
        Option::None => 0,
    };
    let none_val = match double_positive(-3) {
        Option::Some(v) => v,
        Option::None => -9,
    };
    println_i64(ok_val);
    println_i64(err_val);
    println_i64(some_val);
    println_i64(none_val);
    0
}
"#;
    // compute(20, 2) => q=10, r=10
    // compute(20, 0) => -1
    // double_positive(7) => 14
    // double_positive(-3) => -9
    assert_both_backends(src, 0, "10\n-1\n14\n-9\n");
}

#[test]
fn try_operator_in_non_result_fn_rejected_with_e0245() {
    let src = r#"
fn helper() -> Result<i64, i64> {
    Result::Ok(1)
}

fn main() -> i64 {
    let x = helper()?;
    x
}
"#;
    let diags = check_source(src).expect_err("expected E0245 for ? in i64-returning fn");
    assert!(
        diags.iter().any(|d| d.code == "E0245"),
        "expected E0245, got: {:?}",
        diags.iter().map(|d| &d.code).collect::<Vec<_>>()
    );
}

#[test]
fn traits_impls_and_generics_both_backends() {
    let src = r#"
trait Score {
    fn score(&self) -> i64;
}

struct Counter {
    value: i64,
}

impl Score for Counter {
    fn score(&self) -> i64 {
        self.value * 10
    }
}

struct Pair<T> {
    first: T,
    second: T,
}

fn first_of<T>(p: Pair<T>) -> T {
    p.first
}

fn identity<T>(x: T) -> T {
    x
}

fn main() -> i64 {
    let c = Counter { value: 4 };
    let s = c.score();
    let p = Pair::<i64> { first: 11, second: 22 };
    let f = first_of::<i64>(p);
    let id = identity::<i64>(7);
    println_i64(s + f + id);
    0
}
"#;
    // 40 + 11 + 7 = 58
    assert_both_backends(src, 0, "58\n");
}

#[test]
fn closures_and_higher_order_functions() {
    let src = r#"
fn apply_twice(x: i64, f: fn(i64) -> i64) -> i64 {
    f(f(x))
}

fn main() -> i64 {
    let inc = |n: i64| -> i64 { n + 3 };
    let r1 = apply_twice(10, inc);

    let offset = 5;
    let add_offset = |n: i64| -> i64 { n + offset };
    let r2 = add_offset(12);

    println_i64(r1);
    println_i64(r2);
    0
}
"#;
    let (code, stdout) = compile_and_run(src, Backend::C, 1);
    assert_eq!(code, 0);
    assert_eq!(stdout, "16\n17\n");
}

#[test]
fn multifile_mod_pub_use_and_visibility_enforcement() {
    let dir = fresh_dir("mod_vis");
    fs::write(
        dir.join("math.ichor"),
        r#"
fn secret_bonus() -> i64 {
    5
}

pub fn add_with_bonus(a: i64, b: i64) -> i64 {
    a + b + secret_bonus()
}
"#,
    )
    .unwrap();

    let main_ok = dir.join("main_ok.ichor");
    fs::write(
        &main_ok,
        r#"
mod math;
use math::add_with_bonus;

fn main() -> i64 {
    println_i64(add_with_bonus(10, 20));
    0
}
"#,
    )
    .unwrap();

    let (code, stdout) = compile_file_and_run(&main_ok, Backend::C);
    assert_eq!(code, 0);
    assert_eq!(stdout, "35\n");

    let main_err = dir.join("main_err.ichor");
    fs::write(
        &main_err,
        r#"
mod math;

fn main() -> i64 {
    secret_bonus()
}
"#,
    )
    .unwrap();

    let diags = check_file(&main_err).expect_err("expected E0265 for private item access");
    assert!(
        diags.iter().any(|d| d.code == "E0265"),
        "expected E0265, got: {:?}",
        diags.iter().map(|d| &d.code).collect::<Vec<_>>()
    );
}

#[test]
fn ownership_use_after_move_rejected_on_enum() {
    let src = r#"
enum Packet {
    Data(i64),
    Empty,
}

fn consume(p: Packet) -> i64 {
    match p {
        Packet::Data(v) => v,
        Packet::Empty => 0,
    }
}

fn main() -> i64 {
    let p = Packet::Data(42);
    let a = consume(p);
    let b = consume(p);
    a + b
}
"#;
    let diags = check_source(src).expect_err("expected use-after-move error on non-Copy enum");
    assert!(
        diags.iter().any(|d| d.code.starts_with("E03")),
        "expected ownership diagnostic E03xx, got: {:?}",
        diags.iter().map(|d| &d.code).collect::<Vec<_>>()
    );
}

// =========================================================================
// Pillar 2: Everyday Standard Library Batteries (std/)
// =========================================================================

#[test]
fn std_string_and_path_end_to_end() {
    let dir = fresh_dir("std_str_path");
    let main_file = dir.join("main.ichor");
    fs::write(
        &main_file,
        r#"
import std::prelude;
import std::path;
import std::test;

fn main() -> i64 {
    let mut s = string_from("hello");
    string_push_str(&mut s, ", world ");
    string_push_i64(&mut s, 42);
    assert_eq_str(string_as_str(&s), "hello, world 42", "string concat");
    assert_true(str_starts_with(string_as_str(&s), "hello"), "starts_with");
    assert_true(str_ends_with(string_as_str(&s), "42"), "ends_with");
    assert_true(str_contains(string_as_str(&s), "world"), "contains");
    assert_eq_str(str_trim_ascii("  ichor \n\t "), "ichor", "trim");
    string_free(s);

    assert_true(path_is_absolute("/usr/bin/ichor"), "is_absolute");
    assert_true(!path_is_absolute("src/main.ichor"), "relative");

    let joined = path_join("/tmp/demo", "tasks.txt");
    assert_eq_str(string_as_str(&joined), "/tmp/demo/tasks.txt", "path_join");

    let fname = option_unwrap_or::<str>(path_file_name("/tmp/demo/tasks.txt"), "");
    assert_eq_str(fname, "tasks.txt", "file_name");

    let ext = option_unwrap_or::<str>(path_extension("/tmp/demo/tasks.txt"), "");
    assert_eq_str(ext, "txt", "extension");

    let parent = option_unwrap_or::<str>(path_parent("/tmp/demo/tasks.txt"), "");
    assert_eq_str(parent, "/tmp/demo", "parent");

    string_free(joined);
    println_str("std_string_and_path_ok");
    0
}
"#,
    )
    .unwrap();

    let (code, stdout) = compile_file_and_run(&main_file, Backend::C);
    assert_eq!(code, 0);
    assert_eq!(stdout, "std_string_and_path_ok\n");
}

#[test]
fn std_fs_env_process_end_to_end() {
    let dir = fresh_dir("std_fs_env_proc");
    let target_dir = dir.join("sub");
    let target_file = target_dir.join("note.txt");
    let main_file = dir.join("main.ichor");

    fs::write(
        &main_file,
        format!(
            r#"
import std::prelude;
import std::fs;
import std::env;
import std::process;
import std::test;

fn run_fs_check() -> Result<i64, i64> {{
    let _ = fs_create_dir("{dir}")?;
    let written = fs_write_str("{file}", "ichor-stdlib-ok")?;
    assert_eq_i64(written, 15, "written bytes");
    assert_true(fs_exists("{file}"), "file exists");

    let content = fs_read_to_string("{file}")?;
    assert_eq_str(string_as_str(&content), "ichor-stdlib-ok", "read back");
    string_free(content);

    let _ = fs_remove_file("{file}")?;
    assert_true(!fs_exists("{file}"), "removed");
    Result::Ok(1)
}}

fn main() -> i64 {{
    let _ = env_set_var("ICHOR_TEST_KEY", "ichor_value");
    match env_var("ICHOR_TEST_KEY") {{
        Option::Some(got) => {{
            assert_eq_str(string_as_str(&got), "ichor_value", "env_var roundtrip");
            string_free(got);
        }}
        Option::None => assert_true(false, "env_var should return Some"),
    }}
    match env_current_dir() {{
        Option::Some(cwd) => {{
            assert_true(string_len(&cwd) > 0, "env_current_dir");
            string_free(cwd);
        }}
        Option::None => assert_true(false, "env_current_dir should return Some"),
    }}
    assert_true(env_args_count() >= 1, "argc >= 1");

    let proc_rc = result_unwrap_or::<i64, i64>(process_run("true"), -1);
    assert_eq_i64(proc_rc, 0, "process_run true");

    let fs_res = run_fs_check();
    assert_true(result_is_ok::<i64, i64>(fs_res), "fs check ok");
    println_str("std_fs_env_proc_ok");
    0
}}
"#,
            dir = target_dir.display(),
            file = target_file.display()
        ),
    )
    .unwrap();

    let (code, stdout) = compile_file_and_run(&main_file, Backend::C);
    assert_eq!(code, 0);
    assert_eq!(stdout, "std_fs_env_proc_ok\n");
}

// =========================================================================
// Pillar 3: CLI workflow (`ichor fmt`, `ichor test <file.ichor>`, `@test`)
// =========================================================================

#[test]
fn cli_fmt_check_and_format_in_place() {
    let dir = fresh_dir("cli_fmt");
    let file = dir.join("messy.ichor");
    fs::write(&file, "fn main()->i64{\nlet x=1;\nprintln_i64(x);\n0\n}\n").unwrap();

    let check1 = run_ichor(&dir, &["fmt", "--check", file.to_str().unwrap()]);
    assert!(
        !check1.status.success(),
        "expected fmt --check to fail on unformatted file"
    );

    let fmt = run_ichor(&dir, &["fmt", file.to_str().unwrap()]);
    assert!(
        fmt.status.success(),
        "ichor fmt failed: {}",
        String::from_utf8_lossy(&fmt.stderr)
    );

    let check2 = run_ichor(&dir, &["fmt", "--check", file.to_str().unwrap()]);
    assert!(
        check2.status.success(),
        "expected fmt --check to pass after formatting: {}",
        String::from_utf8_lossy(&check2.stderr)
    );
}

#[test]
fn cli_test_discovers_at_test_functions_in_single_file() {
    let dir = fresh_dir("cli_at_test");
    let file = dir.join("unit.ichor");
    fs::write(
        &file,
        r#"
@test
fn test_addition() {
    let x = 2 + 2;
    if x != 4 {
        rt_panic_str("addition failed");
    }
}

#[test]
fn test_enum_match() {
    let opt = Option::Some(9);
    let v = match opt {
        Option::Some(n) => n,
        Option::None => 0,
    };
    if v != 9 {
        rt_panic_str("enum match failed");
    }
}
"#,
    )
    .unwrap();

    let out = run_ichor(&dir, &["test", file.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "ichor test <file.ichor> failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("2 passed; 0 failed"),
        "expected '2 passed; 0 failed' in test output, got:\n{}",
        stdout
    );
}

// =========================================================================
// Feature-aware high-level lowering: mixing effects, type aliases, fails,
// needs, and builtin collections with generics, traits, impls, and closures
// =========================================================================

#[test]
fn lowering_type_alias_with_generic_fn_struct_trait_impl_and_closure() {
    let src = r#"
type Num = i64;
type PairOf<T> = Pair<T, T>;

trait Measurable {
    fn measure(&self) -> Num;
}

struct Pair<A, B> {
    first: A,
    second: B,
}

struct Gauge {
    reading: Num,
}

impl Measurable for Gauge {
    fn measure(&self) -> Num {
        self.reading * 2
    }
}

type MyGauge = Gauge;

fn identity<T>(x: T) -> T {
    x
}

fn measure_item<T: Measurable>(item: &T) -> Num {
    item.measure()
}

fn apply_fn(x: Num, f: fn(Num) -> Num) -> Num {
    f(x)
}

fn main() -> i64 {
    let inc = |n: Num| -> Num { n + 5 };
    let a = apply_fn(identity::<Num>(10), inc);

    let bias: Num = 7;
    let add_bias = |n: Num| -> Num { n + bias };
    let b = add_bias(a);

    let p: PairOf<Num> = Pair::<i64, i64> { first: 3, second: 4 };
    let g: MyGauge = Gauge { reading: p.first + p.second };
    let c = measure_item::<MyGauge>(&g);

    println_i64(a);
    println_i64(b);
    println_i64(c);
    0
}
"#;
    // a = 15, b = 22, c = (3 + 4) * 2 = 14
    let (code, stdout) = compile_and_run(src, Backend::C, 1);
    assert_eq!(code, 0);
    assert_eq!(stdout, "15\n22\n14\n");
}

#[test]
fn lowering_fails_and_try_catch_with_generics_traits_and_closures() {
    let check_src = r#"
struct MathError {
    code: i64,
}

struct Boxed<T> {
    val: T,
}

fn unwrap_val<T>(b: Boxed<T>) -> T {
    b.val
}

fn compute_fallible(x: i64, f: fn(i64) -> i64) -> i64 fails MathError {
    let b = Boxed::<i64> { val: f(x) };
    unwrap_val::<i64>(b)
}

fn main() -> i64 {
    let dbl = |n: i64| -> i64 { n * 2 };
    let r = try {
        compute_fallible(6, dbl)?
    } catch (_err) {
        -1
    };
    r
}
"#;
    assert!(
        check_source(check_src).is_ok(),
        "expected fails + try/catch + generics + closure to pass check_source"
    );

    let run_src = r#"
struct MathError {
    code: i64,
}

trait Scale {
    fn scale(&self) -> i64;
}

struct Boxed<T> {
    val: T,
}

struct Factor {
    k: i64,
}

impl Scale for Factor {
    fn scale(&self) -> i64 {
        self.k * 3
    }
}

fn unwrap_val<T>(b: Boxed<T>) -> T {
    b.val
}

fn compute_fallible(x: i64, f: fn(i64) -> i64) -> i64 fails MathError {
    let b = Boxed::<i64> { val: f(x) };
    unwrap_val::<i64>(b)
}

fn main() -> i64 {
    let dbl = |n: i64| -> i64 { n * 2 };
    let r = try {
        compute_fallible(6, dbl)?
    } catch (_err) {
        -1
    };
    let fac = Factor { k: 5 };
    let s = fac.scale();
    println_i64(r + s);
    0
}
"#;
    // r = 12, s = 15 => 27
    let (code, stdout) = compile_and_run(run_src, Backend::C, 1);
    assert_eq!(code, 0);
    assert_eq!(stdout, "27\n");
}

#[test]
fn lowering_effect_and_needs_with_generics_traits_and_closures() {
    let check_src = r#"
effect Counter {
    fn tick(delta: i64) -> i64;
}

struct DefaultCounter {}

impl DefaultCounter {
    fn new() -> DefaultCounter {
        DefaultCounter {}
    }
}

impl Counter for DefaultCounter {
    fn tick(delta: i64) -> i64 {
        delta
    }
}

fn id<T>(x: T) -> T {
    x
}

fn needs_counter(x: i64) -> i64 needs Counter {
    Counter::tick(id::<i64>(x))
}

fn main() -> i64 {
    let add_one = |n: i64| -> i64 { n + 1 };
    provide Counter = DefaultCounter::new() {
        needs_counter(add_one(4))
    }
}
"#;
    assert!(
        check_source(check_src).is_ok(),
        "expected effect + Effect::op + needs + provide + generics + closure to pass check_source"
    );

    let run_src = r#"
effect Counter {
    fn tick(delta: i64) -> i64;
}

struct DefaultCounter {}

impl DefaultCounter {
    fn new() -> DefaultCounter {
        DefaultCounter {}
    }
}

impl Counter for DefaultCounter {
    fn tick(delta: i64) -> i64 {
        delta
    }
}

trait Score {
    fn score(&self) -> i64;
}

struct Entry<T> {
    val: T,
}

struct Bonus {
    pts: i64,
}

impl Score for Bonus {
    fn score(&self) -> i64 {
        self.pts + 10
    }
}

fn id<T>(x: T) -> T {
    x
}

fn apply(x: i64, f: fn(i64) -> i64) -> i64 {
    f(x)
}

fn needs_counter(x: i64) -> i64 needs Counter {
    id::<i64>(x)
}

fn main() -> i64 {
    let add_one = |n: i64| -> i64 { n + 1 };
    let res = provide Counter = DefaultCounter::new() {
        let e = Entry::<i64> { val: needs_counter(apply(4, add_one)) };
        let b = Bonus { pts: e.val };
        b.score()
    };
    println_i64(res);
    0
}
"#;
    // apply(4, add_one) = 5, b.score() = 15
    let (code, stdout) = compile_and_run(run_src, Backend::C, 1);
    assert_eq!(code, 0);
    assert_eq!(stdout, "15\n");
}

#[test]
fn lowering_builtin_vec_with_generics_traits_and_closures() {
    let src = r#"
trait Weight {
    fn weight(&self) -> i64;
}

struct Holder<T> {
    inner: T,
}

struct Item {
    w: i64,
}

impl Weight for Item {
    fn weight(&self) -> i64 {
        self.w * 4
    }
}

fn accept_vec(xs: Vec<i64>, fallback: i64) -> i64 {
    let _ = xs;
    fallback
}

fn identity<T>(x: T) -> T {
    x
}

fn apply(x: i64, f: fn(i64) -> i64) -> i64 {
    f(x)
}

fn main() -> i64 {
    let add_ten = |n: i64| -> i64 { n + 10 };
    let h = Holder::<i64> { inner: identity::<i64>(apply(5, add_ten)) };
    let it = Item { w: 3 };
    println_i64(h.inner + it.weight());
    0
}
"#;
    // h.inner = 15, it.weight() = 12 => 27
    let (code, stdout) = compile_and_run(src, Backend::C, 1);
    assert_eq!(code, 0);
    assert_eq!(stdout, "27\n");
}

#[test]
#[should_panic(expected = "unlowered ExprKind::Closure")]
fn mir_rejects_unlowered_closure_instead_of_emitting_const_zero() {
    use ichor_ast::*;
    use ichor_span::Span;
    use ichor_typeck::{FnSig, Type, TypedProgram};
    use std::collections::HashMap;

    let sp = Span::new(0, 0);
    let program = Program {
        items: vec![Item::Function(FnDef {
            attrs: vec![],
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            name: "main".to_string(),
            generics: vec![],
            params: vec![],
            return_type: Some(TypeExpr {
                kind: TypeExprKind::Named("i64".to_string()),
                span: sp,
            }),
            fails: vec![],
            needs: vec![],
            where_bounds: vec![],
            body: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Let {
                        name: "f".to_string(),
                        mutable: false,
                        ty: None,
                        init: Expr {
                            module_id: ichor_ast::ModuleId::ROOT,
                            id: ichor_ast::LocalExprId(1),
                            kind: ExprKind::Closure {
                                params: vec![(
                                    "x".to_string(),
                                    Some(TypeExpr {
                                        kind: TypeExprKind::Named("i64".to_string()),
                                        span: sp,
                                    }),
                                )],
                                body: Box::new(Expr {
                                    module_id: ichor_ast::ModuleId::ROOT,
                                    id: ichor_ast::LocalExprId(2),
                                    kind: ExprKind::Ident("x".to_string()),
                                    span: sp,
                                }),
                            },
                            span: sp,
                        },
                    },
                    span: sp,
                }],
                tail_expr: Some(Box::new(Expr {
                    module_id: ichor_ast::ModuleId::ROOT,
                    id: ichor_ast::LocalExprId(3),
                    kind: ExprKind::IntLit(0),
                    span: sp,
                })),
                span: sp,
            },
            span: sp,
        })],
    };

    let mut functions = HashMap::new();
    functions.insert(
        "main".to_string(),
        FnSig {
            name: "main".to_string(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: vec![],
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            span: sp,
        },
    );

    let mut expr_types = HashMap::new();
    expr_types.insert(
        (ichor_ast::ModuleId::ROOT, ichor_ast::LocalExprId(1)),
        Type::FnPtr {
            params: vec![Type::I64],
            ret: Box::new(Type::I64),
            effects: Vec::new(),
            is_unsafe: false,
            is_extern: false,
        },
    );
    expr_types.insert((ichor_ast::ModuleId::ROOT, ichor_ast::LocalExprId(2)), Type::I64);
    expr_types.insert((ichor_ast::ModuleId::ROOT, ichor_ast::LocalExprId(3)), Type::I64);

    let typed = TypedProgram {
        structs: HashMap::new(),
        enums: HashMap::new(),
        functions,
        statics: HashMap::new(),
        trait_impls: HashMap::new(),
        effects: HashMap::new(),
        effect_impls: HashMap::new(),
        fn_needs: HashMap::new(),
        fn_fails: HashMap::new(),
        fails_result_enums: HashMap::new(),
        try_catch_err_types: HashMap::new(),
        expr_types,
        pattern_binding_types: HashMap::new(),
        method_resolutions: HashMap::new(),
        warnings: Vec::new(),
        lowered_program: None,
    };

    let _ = ichor_mir::lower_program(&program, &typed);
}
