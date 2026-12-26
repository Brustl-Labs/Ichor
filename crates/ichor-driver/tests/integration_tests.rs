use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use ichor_driver::{
    check_source, compile_source, default_output_path, discover_source_files, is_ichor_source_path,
    load_source_file, render_diagnostics, validate_source_path, Backend, CompileOptions, EmitKind,
    ExecCommandExt, SOURCE_EXTENSION,
};

static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_bin_path(prefix: &str) -> PathBuf {
    let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ichor_test_{}_{}_{}",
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

fn compile_and_run(source: &str, backend: Backend, opt_level: u8) -> (i32, String) {
    let bin = temp_bin_path("run");
    let opts = CompileOptions {
        backend,
        opt_level,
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

fn assert_both_backends(source: &str, expected_code: i32, expected_stdout: &str) {
    for (backend, opt) in [(Backend::Native, 0), (Backend::C, 2)] {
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

fn assert_compile_error(source: &str, expected_code: &str) {
    match check_source(source) {
        Ok(_) => panic!(
            "expected compile error {}, but program type/borrow-checked cleanly:\n{}",
            expected_code, source
        ),
        Err(diags) => {
            let found = diags.iter().any(|d| d.code == expected_code);
            assert!(
                found,
                "expected error code {}, but got:\n{}",
                expected_code,
                render_diagnostics("test.ichor", source, &diags)
            );
        }
    }
}

// ============================================================================
// POSITIVE END-TO-END TESTS (EXECUTED ON BOTH NATIVE x86_64 AND C11 BACKENDS)
// ============================================================================

#[test]
fn test_arithmetic_and_printing() {
    let src = r#"
        fn main() {
            let a = 10 + 20 * 3;
            let b = (100 - 40) / 5;
            let c = 17 % 5;
            let d = -42;
            let e = 0;
            println_i64(a);
            println_i64(b);
            println_i64(c);
            println_i64(d);
            println_i64(e);
            println_bool(a > b && c == 2);
            println_bool(a < b || false);
        }
    "#;
    assert_both_backends(src, 0, "70\n12\n2\n-42\n0\ntrue\nfalse\n");
}

#[test]
fn test_recursive_fibonacci() {
    let src = r#"
        fn fib(n: i64) -> i64 {
            if n <= 1 {
                return n;
            }
            return fib(n - 1) + fib(n - 2);
        }
        fn main() {
            println_i64(fib(20));
        }
    "#;
    assert_both_backends(src, 0, "6765\n");
}

#[test]
fn test_many_function_arguments() {
    // Tests >6 parameters (SysV register + stack argument passing in native x86_64 backend)
    let src = r#"
        fn sum8(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64 {
            return a + b + c + d + e + f + g + h;
        }
        fn main() {
            println_i64(sum8(1, 2, 3, 4, 5, 6, 7, 8));
        }
    "#;
    assert_both_backends(src, 0, "36\n");
}

#[test]
fn test_loops_break_continue() {
    let src = r#"
        fn main() {
            let mut i = 0;
            let mut sum = 0;
            while i < 20 {
                i += 1;
                if i % 2 == 0 {
                    continue;
                }
                if i > 11 {
                    break;
                }
                sum += i;
            }
            println_i64(sum);
        }
    "#;
    // 1 + 3 + 5 + 7 + 9 + 11 = 36
    assert_both_backends(src, 0, "36\n");
}

#[test]
fn test_references_and_nll_borrows() {
    let src = r#"
        fn bump(x: &mut i64, delta: i64) {
            *x = *x + delta;
        }
        fn read(x: &i64) -> i64 {
            return *x * 2;
        }
        fn main() {
            let mut v = 10;
            let r1 = &v;
            println_i64(read(r1));
            // r1 is no longer used after this point -> NLL releases shared borrow
            let r2 = &mut v;
            *r2 = 25;
            bump(&mut v, 17);
            println_i64(v);
        }
    "#;
    assert_both_backends(src, 0, "20\n42\n");
}

#[test]
fn test_structs_and_field_mutation() {
    let src = r#"
        struct Point {
            x: i64,
            y: i64,
        }
        fn shift(p: &mut Point, dx: i64, dy: i64) {
            p.x = p.x + dx;
            p.y = p.y + dy;
        }
        fn manhattan(p: &Point) -> i64 {
            return p.x + p.y;
        }
        fn main() {
            let mut pt = Point { x: 3, y: 4 };
            shift(&mut pt, 10, 20);
            println_i64(manhattan(&pt));
        }
    "#;
    assert_both_backends(src, 0, "37\n");
}

#[test]
fn test_arrays_and_sieve_of_eratosthenes() {
    let src = r#"
        fn count_primes() -> i64 {
            let mut is_prime: [i64; 100] = [1; 100];
            is_prime[0] = 0;
            is_prime[1] = 0;
            let mut p = 2;
            while p * p < 100 {
                if is_prime[p] == 1 {
                    let mut m = p * p;
                    while m < 100 {
                        is_prime[m] = 0;
                        m += p;
                    }
                }
                p += 1;
            }
            let mut count = 0;
            let mut i = 0;
            while i < 100 {
                count += is_prime[i];
                i += 1;
            }
            return count;
        }
        fn main() {
            println_i64(count_primes());
        }
    "#;
    // There are 25 primes below 100
    assert_both_backends(src, 0, "25\n");
}

#[test]
fn test_main_exit_code() {
    let src = r#"
        fn main() -> i64 {
            return 42;
        }
    "#;
    assert_both_backends(src, 42, "");
}

// ============================================================================
// HEAP OWNERSHIP (Box<T>, RAII DROPS) & FLOATS ON C11 BACKEND
// ============================================================================

#[test]
fn test_box_ownership_and_raii_drop() {
    let src = r#"
        fn consume(b: Box<i64>) -> i64 {
            let val = *b;
            return val + 1;
        }
        fn main() {
            let mut a = box_new(41);
            *a = 99;
            let r = &a;
            println_i64(**r);
            let moved = a;
            println_i64(consume(moved));
        }
    "#;
    // Verify MIR contains deterministic Drop statements
    let mir_res = compile_source(
        src,
        &CompileOptions {
            emit: EmitKind::Mir,
            ..Default::default()
        },
    )
    .unwrap();
    let mir_text = mir_res.emitted_text.unwrap();
    assert!(mir_text.contains("Drop {"), "expected RAII Drop in MIR:\n{}", mir_text);

    let (code, stdout) = compile_and_run(src, Backend::C, 2);
    assert_eq!(code, 0);
    assert_eq!(stdout, "99\n100\n");
}

#[test]
fn test_floats_and_casts() {
    let src = r#"
        fn main() {
            let x: f64 = 2.5;
            let y: f64 = 4.0;
            let prod = x * y;
            let n = prod as i64;
            println_i64(n);
            println_f64(prod);
        }
    "#;
    let (code, stdout) = compile_and_run(src, Backend::C, 2);
    assert_eq!(code, 0);
    assert_eq!(stdout, "10\n10.000000\n");
}

#[test]
fn test_incremental_cache_hit() {
    let src = "fn main() { println_i64(123); }";
    let cache_dir = std::env::temp_dir().join(format!("ichor_cache_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache_dir);
    let bin = temp_bin_path("cached");
    let opts = CompileOptions {
        backend: Backend::Native,
        opt_level: 0,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: Some(cache_dir.clone()),
        ..Default::default()
    };
    let r1 = compile_source(src, &opts).unwrap();
    assert!(!r1.timings.cache_hit);
    let r2 = compile_source(src, &opts).unwrap();
    assert!(r2.timings.cache_hit);
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_dir_all(&cache_dir);
}

// ============================================================================
// NEGATIVE COMPILE-TIME MEMORY & TYPE SAFETY TESTS
// ============================================================================

#[test]
fn test_reject_use_after_move_box() {
    let src = r#"
        fn main() {
            let a = box_new(10);
            let b = a;
            println_i64(*a);
            println_i64(*b);
        }
    "#;
    assert_compile_error(src, "E0301");
}

#[test]
fn test_reject_double_move_box() {
    let src = r#"
        fn main() {
            let a = box_new(10);
            let b = a;
            let c = a;
            println_i64(*b + *c);
        }
    "#;
    assert_compile_error(src, "E0301");
}

#[test]
fn test_reject_use_after_move_struct() {
    let src = r#"
        struct Pair { a: i64, b: i64 }
        fn take(p: Pair) -> i64 { return p.a; }
        fn main() {
            let p = Pair { a: 1, b: 2 };
            let x = take(p);
            let y = take(p);
            println_i64(x + y);
        }
    "#;
    assert_compile_error(src, "E0301");
}

#[test]
fn test_reject_conditional_move() {
    let src = r#"
        fn main() {
            let a = box_new(5);
            if true {
                let b = a;
                println_i64(*b);
            }
            println_i64(*a);
        }
    "#;
    assert_compile_error(src, "E0301");
}

#[test]
fn test_reject_assign_to_immutable() {
    let src = r#"
        fn main() {
            let x = 10;
            x = 20;
        }
    "#;
    assert_compile_error(src, "E0302");
}

#[test]
fn test_reject_mut_borrow_of_immutable() {
    let src = r#"
        fn main() {
            let x = 10;
            let r = &mut x;
            *r = 20;
        }
    "#;
    assert_compile_error(src, "E0303");
}

#[test]
fn test_reject_assign_through_immutable_ref() {
    let src = r#"
        fn main() {
            let mut x = 10;
            let r = &x;
            *r = 20;
        }
    "#;
    assert_compile_error(src, "E0304");
}

#[test]
fn test_reject_mut_borrow_while_shared_borrowed() {
    let src = r#"
        fn main() {
            let mut x = 10;
            let r1 = &x;
            let r2 = &mut x;
            *r2 = 20;
            println_i64(*r1);
        }
    "#;
    assert_compile_error(src, "E0305");
}

#[test]
fn test_reject_double_mut_borrow() {
    let src = r#"
        fn main() {
            let mut x = 10;
            let r1 = &mut x;
            let r2 = &mut x;
            *r2 = 20;
            *r1 = 30;
        }
    "#;
    assert_compile_error(src, "E0305");
}

#[test]
fn test_reject_aliasing_mut_borrows_in_call() {
    let src = r#"
        fn swap(a: &mut i64, b: &mut i64) {
            let t = *a;
            *a = *b;
            *b = t;
        }
        fn main() {
            let mut x = 1;
            swap(&mut x, &mut x);
        }
    "#;
    assert_compile_error(src, "E0305");
}

#[test]
fn test_reject_shared_borrow_while_mut_borrowed() {
    let src = r#"
        fn main() {
            let mut x = 10;
            let r1 = &mut x;
            let r2 = &x;
            println_i64(*r2);
            *r1 = 20;
        }
    "#;
    assert_compile_error(src, "E0306");
}

#[test]
fn test_reject_mutate_while_borrowed() {
    let src = r#"
        fn main() {
            let mut x = 10;
            let r = &x;
            x = 20;
            println_i64(*r);
        }
    "#;
    assert_compile_error(src, "E0307");
}

#[test]
fn test_reject_move_while_borrowed() {
    let src = r#"
        fn main() {
            let a = box_new(10);
            let r = &a;
            let b = a;
            println_i64(**r);
            println_i64(*b);
        }
    "#;
    assert_compile_error(src, "E0308");
}

#[test]
fn test_reject_returning_dangling_reference() {
    let src = r#"
        fn dangling() -> &i64 {
            let x = 42;
            return &x;
        }
        fn main() {}
    "#;
    assert_compile_error(src, "E0309");
}

#[test]
fn test_reject_returning_dangling_reference_indirect() {
    let src = r#"
        fn dangling() -> &i64 {
            let x = 42;
            let r = &x;
            return r;
        }
        fn main() {}
    "#;
    assert_compile_error(src, "E0309");
}

#[test]
fn test_reject_type_mismatches() {
    assert_compile_error("fn bad() -> i64 { return true; }", "E0203");
    assert_compile_error("fn main() { let x: i64 = true; }", "E0205");
    assert_compile_error("fn main() { if 123 { println_i64(1); } }", "E0207");
    assert_compile_error("fn main() { println_i64(unknown_var); }", "E0211");
    assert_compile_error("fn main() { let x = 1 + true; }", "E0213");
    assert_compile_error("fn f(a: i64) {} fn main() { f(1, 2); }", "E0225");
}

#[test]
fn test_ichor_extension_validation_and_loader() {
    assert_eq!(SOURCE_EXTENSION, "ichor");
    assert!(is_ichor_source_path(Path::new("main.ichor")));
    assert!(is_ichor_source_path(Path::new("examples/hello.ichor")));
    assert!(!is_ichor_source_path(Path::new("main.ich")));
    assert!(!is_ichor_source_path(Path::new("main.rs")));
    assert!(!is_ichor_source_path(Path::new("main")));

    assert!(validate_source_path(Path::new("program.ichor")).is_ok());
    let err = validate_source_path(Path::new("program.ich")).unwrap_err();
    assert!(err.contains(".ichor"), "unexpected error: {}", err);

    let err = load_source_file(Path::new("examples/hello.ich")).unwrap_err();
    assert!(err.contains(".ichor"), "unexpected error: {}", err);

    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let src = load_source_file(&workspace_root.join("examples/hello.ichor"))
        .expect("should load examples/hello.ichor");
    assert!(check_source(&src).is_ok());

    assert_eq!(
        default_output_path(Path::new("examples/hello.ichor")),
        PathBuf::from("examples/hello")
    );
}

#[test]
fn test_discover_ichor_source_files() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    let example_files = discover_source_files(&workspace_root.join("examples"))
        .expect("should discover examples/*.ichor");
    let example_names: Vec<String> = example_files
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    for expected in [
        "hello.ichor",
        "ownership.ichor",
        "sieve.ichor",
        "gpu_ui_demo.ichor",
        "sqlite_demo.ichor",
        "http_server_client_demo.ichor",
        "grpc_demo.ichor",
    ] {
        assert!(
            example_names.iter().any(|n| n == expected),
            "expected `{}` to be discovered in examples/, found {:?}",
            expected,
            example_names
        );
    }

    let workload_files = discover_source_files(&workspace_root.join("benchmarks/workloads"))
        .expect("should discover benchmarks/workloads/*.ichor");
    let workload_names: Vec<String> = workload_files
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        workload_names,
        vec![
            "alloc_bench.ichor",
            "branch_heavy.ichor",
            "fib_rec.ichor",
            "func_calls.ichor",
            "mem_copy.ichor",
            "sieve.ichor",
            "string_proc.ichor",
            "sum_loop.ichor",
            "vec_fma.ichor"
        ]
    );
}

#[test]
fn test_native_backend_box_alloc_and_drop_loop() {
    let src = r#"
        struct Pair {
            a: i64,
            b: i64,
        }
        fn bump_pair(p: &mut Pair, delta: i64) {
            p.a = p.a + delta;
            p.b = p.b ^ delta;
        }
        fn main() {
            let mut sum: i64 = 0;
            let mut i: i64 = 0;
            while i < 5000 {
                let mut bx: Box<Pair> = box_new(Pair { a: i, b: i * 2 });
                bump_pair(&mut *bx, 7);
                sum = (sum + bx.a + bx.b) & 2147483647;
                i += 1;
            }
            println_i64(sum);
        }
    "#;
    let (nat_code, nat_out) = compile_and_run(src, Backend::Native, 3);
    let (c_code, c_out) = compile_and_run(src, Backend::C, 3);
    assert_eq!(nat_code, 0);
    assert_eq!(nat_code, c_code);
    assert_eq!(nat_out, c_out);
}

#[test]
fn test_native_backend_high_register_pressure_and_opt3() {
    let src = r#"
        fn mix10(
            a: i64, b: i64, c: i64, d: i64, e: i64,
            f: i64, g: i64, h: i64, i: i64, j: i64
        ) -> i64 {
            let mut s1 = a + b;
            let mut s2 = c * 3 - d;
            let mut s3 = (e ^ f) + g;
            let mut s4 = h + i + j;
            let mut k = 0;
            while k < 20 {
                let sh = k & 3;
                s1 = (s1 + (s2 >> sh)) & 65535;
                s2 = (s2 + (s3 << 1)) & 65535;
                s3 = (s3 ^ (s4 / 3)) & 65535;
                s4 = (s4 + (s1 % 7) + k) & 65535;
                k += 1;
            }
            return s1 + s2 + s3 + s4;
        }
        fn main() {
            let res = mix10(1, 2, 3, 4, 5, 6, 7, 8, 9, 10);
            println_i64(res);
        }
    "#;
    for opt in [0, 3] {
        let (nat_code, nat_out) = compile_and_run(src, Backend::Native, opt);
        let (c_code, c_out) = compile_and_run(src, Backend::C, 3);
        assert_eq!(nat_code, 0);
        assert_eq!(nat_code, c_code);
        assert_eq!(nat_out, c_out, "mismatch at native --opt={}", opt);
    }
}

#[test]
fn test_native_backend_unsigned_u64_ops() {
    let src = r#"
        fn main() {
            let a: u64 = 1000 as u64;
            let b: u64 = 16 as u64;
            let q: i64 = (a / b) as i64;
            let r: i64 = (a % b) as i64;
            let s: i64 = (a >> (3 as u64)) as i64;
            println_i64(q);
            println_i64(r);
            println_i64(s);
            println_bool(a > b);
            println_bool(b < a);
        }
    "#;
    let (nat_code, nat_out) = compile_and_run(src, Backend::Native, 3);
    let (c_code, c_out) = compile_and_run(src, Backend::C, 3);
    assert_eq!(nat_code, 0);
    assert_eq!(nat_code, c_code);
    assert_eq!(nat_out, c_out);
    assert_eq!(nat_out, "62\n8\n125\ntrue\ntrue\n");
}

#[test]
fn test_lexer_parser_diagnostics_render_ichor_filename() {
    let lex_err_src = "fn main() { let x = @; }";
    let lex_diags = check_source(lex_err_src).unwrap_err();
    let lex_rendered = render_diagnostics("broken_lex.ichor", lex_err_src, &lex_diags);
    assert!(lex_rendered.contains("broken_lex.ichor:1:"));

    let parse_err_src = "fn main( { }";
    let parse_diags = check_source(parse_err_src).unwrap_err();
    let parse_rendered = render_diagnostics("broken_parse.ichor", parse_err_src, &parse_diags);
    assert!(parse_rendered.contains("broken_parse.ichor:1:"));
}

#[test]
fn test_native_elf64_parallel_compile_and_execute_stress() {
    const THREADS: usize = 8;
    const ITERS_PER_THREAD: usize = 15;

    let mut handles = Vec::with_capacity(THREADS);
    for t in 0..THREADS {
        handles.push(std::thread::spawn(move || {
            for iter in 0..ITERS_PER_THREAD {
                let expected = (t * 100 + iter + 1) as i64;
                let src = format!(
                    "fn compute(x: i64) -> i64 {{ x + 0 }}\nfn main() -> i64 {{ println_i64(compute({})); 0 }}\n",
                    expected
                );
                let (code, stdout) = compile_and_run(&src, Backend::Native, 0);
                assert_eq!(code, 0, "thread {} iter {} exited non-zero", t, iter);
                assert_eq!(
                    stdout.trim(),
                    expected.to_string(),
                    "thread {} iter {} produced wrong output",
                    t,
                    iter
                );
            }
        }));
    }

    for handle in handles {
        handle.join().expect("stress worker thread panicked");
    }
}
