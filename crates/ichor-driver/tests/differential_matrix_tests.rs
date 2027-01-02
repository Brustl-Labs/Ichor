mod common;

use std::fs;
use std::path::Path;

use common::{execute_compiled_binary, fresh_dir, run_ichor, temp_bin_path};
use ichor_driver::{
    compile_file, compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
};

const OPT_LEVELS: [u8; 4] = [0, 1, 2, 3];

/// Full-language backends available on every supported host platform.
fn full_language_backends() -> Vec<Backend> {
    vec![Backend::C, Backend::Llvm, Backend::Cranelift]
}

/// All host-supported backends, including the direct x86_64 Linux ELF64 native backend.
fn host_all_backends() -> Vec<Backend> {
    let mut backends = full_language_backends();
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        backends.push(Backend::Native);
    }
    backends
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RunOutcome {
    exit_code: i32,
    stdout: String,
    stderr: String,
}

fn compile_source_and_capture(
    source: &str,
    backend: Backend,
    opt_level: u8,
    overflow_checks: Option<bool>,
) -> RunOutcome {
    let bin = temp_bin_path(&format!("diff_mat_{:?}_o{}", backend, opt_level));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        overflow_checks,
        ..Default::default()
    };
    if let Err(diags) = compile_source(source, &opts) {
        panic!(
            "compilation failed ({:?} --opt={} overflow={:?}):\n{}",
            backend,
            opt_level,
            overflow_checks,
            render_diagnostics("differential_matrix.ichor", source, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = fs::remove_file(&bin);
    RunOutcome {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

fn compile_file_and_capture(
    path: &Path,
    backend: Backend,
    opt_level: u8,
    overflow_checks: Option<bool>,
) -> RunOutcome {
    let bin = temp_bin_path(&format!("diff_file_{:?}_o{}", backend, opt_level));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        overflow_checks,
        ..Default::default()
    };
    if let Err(diags) = compile_file(path, &opts) {
        let src = fs::read_to_string(path).unwrap_or_default();
        panic!(
            "compilation failed for {} ({:?} --opt={} overflow={:?}):\n{}",
            path.display(),
            backend,
            opt_level,
            overflow_checks,
            render_diagnostics(&path.display().to_string(), &src, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = fs::remove_file(&bin);
    RunOutcome {
        exit_code: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    }
}

/// Differential oracle: compiles and executes `source` across every `(backend, opt_level)`
/// combination and asserts identical `exit_code`, `stdout`, and `stderr`, as well as
/// matching `expected_code`, `expected_stdout`, and `expected_stderr`.
#[allow(clippy::too_many_arguments)]
fn assert_differential_matrix(
    label: &str,
    source: &str,
    backends: &[Backend],
    opt_levels: &[u8],
    overflow_checks: Option<bool>,
    expected_code: i32,
    expected_stdout: &str,
    expected_stderr: &str,
) {
    assert!(!backends.is_empty(), "{}: empty backend list", label);
    assert!(!opt_levels.is_empty(), "{}: empty opt_level list", label);

    let mut baseline: Option<((Backend, u8), RunOutcome)> = None;

    for &backend in backends {
        for &opt_level in opt_levels {
            let outcome = compile_source_and_capture(source, backend, opt_level, overflow_checks);
            if let Some(((base_backend, base_opt), ref base_outcome)) = baseline {
                assert_eq!(
                    outcome.exit_code, base_outcome.exit_code,
                    "[{}] exit_code mismatch: {:?} --opt={} ({}) != {:?} --opt={} ({})",
                    label, backend, opt_level, outcome.exit_code, base_backend, base_opt, base_outcome.exit_code
                );
                assert_eq!(
                    outcome.stdout, base_outcome.stdout,
                    "[{}] stdout mismatch: {:?} --opt={} != {:?} --opt={}\n--- got ---\n{}\n--- baseline ---\n{}",
                    label, backend, opt_level, base_backend, base_opt, outcome.stdout, base_outcome.stdout
                );
                assert_eq!(
                    outcome.stderr, base_outcome.stderr,
                    "[{}] stderr mismatch: {:?} --opt={} != {:?} --opt={}\n--- got ---\n{}\n--- baseline ---\n{}",
                    label, backend, opt_level, base_backend, base_opt, outcome.stderr, base_outcome.stderr
                );
            } else {
                baseline = Some(((backend, opt_level), outcome));
            }
        }
    }

    let ((base_backend, base_opt), base_outcome) = baseline.expect("at least one matrix cell");
    assert_eq!(
        base_outcome.exit_code, expected_code,
        "[{}] unexpected exit_code on baseline {:?} --opt={}",
        label, base_backend, base_opt
    );
    assert_eq!(
        base_outcome.stdout, expected_stdout,
        "[{}] unexpected stdout on baseline {:?} --opt={}",
        label, base_backend, base_opt
    );
    assert_eq!(
        base_outcome.stderr, expected_stderr,
        "[{}] unexpected stderr on baseline {:?} --opt={}",
        label, base_backend, base_opt
    );
}

fn assert_file_differential_matrix(
    label: &str,
    path: &Path,
    backends: &[Backend],
    opt_levels: &[u8],
    expected_code: i32,
    expected_stdout: &str,
    expected_stderr: &str,
) {
    let mut baseline: Option<((Backend, u8), RunOutcome)> = None;

    for &backend in backends {
        for &opt_level in opt_levels {
            let outcome = compile_file_and_capture(path, backend, opt_level, None);
            if let Some(((base_backend, base_opt), ref base_outcome)) = baseline {
                assert_eq!(
                    outcome.exit_code, base_outcome.exit_code,
                    "[{}] exit_code mismatch: {:?} --opt={} ({}) != {:?} --opt={} ({})",
                    label, backend, opt_level, outcome.exit_code, base_backend, base_opt, base_outcome.exit_code
                );
                assert_eq!(
                    outcome.stdout, base_outcome.stdout,
                    "[{}] stdout mismatch: {:?} --opt={} != {:?} --opt={}\n--- got ---\n{}\n--- baseline ---\n{}",
                    label, backend, opt_level, base_backend, base_opt, outcome.stdout, base_outcome.stdout
                );
                assert_eq!(
                    outcome.stderr, base_outcome.stderr,
                    "[{}] stderr mismatch: {:?} --opt={} != {:?} --opt={}\n--- got ---\n{}\n--- baseline ---\n{}",
                    label, backend, opt_level, base_backend, base_opt, outcome.stderr, base_outcome.stderr
                );
            } else {
                baseline = Some(((backend, opt_level), outcome));
            }
        }
    }

    let ((base_backend, base_opt), base_outcome) = baseline.expect("at least one matrix cell");
    assert_eq!(
        base_outcome.exit_code, expected_code,
        "[{}] unexpected exit_code on baseline {:?} --opt={}",
        label, base_backend, base_opt
    );
    assert_eq!(
        base_outcome.stdout, expected_stdout,
        "[{}] unexpected stdout on baseline {:?} --opt={}",
        label, base_backend, base_opt
    );
    assert_eq!(
        base_outcome.stderr, expected_stderr,
        "[{}] unexpected stderr on baseline {:?} --opt={}",
        label, base_backend, base_opt
    );
}

// =========================================================================
// 1. Loops & Control Flow (nested loops, break/continue, phi cycles, early return)
// =========================================================================

#[test]
fn diff_matrix_loops_and_control_flow() {
    let src = r#"
        fn find_first_pair_sum(target: i64) -> i64 {
            let mut i: i64 = 1;
            while i <= 10 {
                let mut j: i64 = 1;
                while j <= 10 {
                    if (i + j) % 2 == 0 {
                        j += 1;
                        continue;
                    }
                    if i * j == target {
                        return i * 100 + j;
                    }
                    if j > 8 {
                        break;
                    }
                    j += 1;
                }
                i += 1;
            }
            return -1;
        }

        fn rotate_triples(steps: i64) -> i64 {
            let mut a: i64 = 1;
            let mut b: i64 = 2;
            let mut c: i64 = 3;
            let mut k: i64 = 0;
            while k < steps {
                let next_a = b + c;
                let next_b = a + 1;
                let next_c = b;
                a = next_a;
                b = next_b;
                c = next_c;
                k += 1;
            }
            return a * 1000 + b * 10 + c;
        }

        fn main() -> i64 {
            let mut total: i64 = 0;
            let mut outer: i64 = 0;
            while outer < 6 {
                let mut inner: i64 = 0;
                while inner < 6 {
                    inner += 1;
                    if inner == 3 {
                        continue;
                    }
                    if outer == 4 && inner == 5 {
                        break;
                    }
                    total += outer * 10 + inner;
                }
                outer += 1;
            }
            println_i64(total);
            println_i64(find_first_pair_sum(12));
            println_i64(find_first_pair_sum(999));
            println_i64(rotate_triples(7));
            return 3;
        }
    "#;

    let backends = host_all_backends();
    // outer=0..5, inner in {1,2,4,5,6} (sum=18, count=5) except outer=4 stops at inner=5 => {1,2,4} (sum=7, count=3):
    // full rows sum of outer*10*5 + 18 for outer in {0,1,2,3,5}:
    //   outer=0: 18
    //   outer=1: 68
    //   outer=2: 118
    //   outer=3: 168
    //   outer=4: 40*3 + 7 = 127
    //   outer=5: 268
    // total = 18+68+118+168+127+268 = 767
    // find_first_pair_sum(12): i=3, j=4 => (3+4)=7 odd, 3*4=12 => 304
    // rotate_triples(7):
    //   k=0: (1,2,3) -> (5,2,2)
    //   k=1: (5,2,2) -> (4,6,2)
    //   k=2: (4,6,2) -> (8,5,6)
    //   k=3: (8,5,6) -> (11,9,5)
    //   k=4: (11,9,5) -> (14,12,9)
    //   k=5: (14,12,9) -> (21,15,12)
    //   k=6: (21,15,12) -> (27,22,15)
    //   27*1000 + 22*10 + 15 = 27235
    assert_differential_matrix(
        "loops_and_control_flow",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        3,
        "767\n304\n-1\n27235\n",
        "",
    );
}

// =========================================================================
// 2. Aliasing & Borrows (&T, &mut T, reborrows, disjoint fields, sret aliasing)
// =========================================================================

#[test]
fn diff_matrix_aliasing_and_borrows() {
    let src = r#"
        struct Vec4 {
            x: i64,
            y: i64,
            z: i64,
            w: i64,
        }

        #[inline(never)]
        fn add_scaled(dst: &mut i64, src: &i64, factor: i64) {
            *dst = *dst + (*src) * factor;
        }

        #[inline(never)]
        fn swap_fields(v: &mut Vec4) {
            let tmp = v.x;
            v.x = v.w;
            v.w = tmp;
            let tmp2 = v.y;
            v.y = v.z;
            v.z = tmp2;
        }

        #[inline(never)]
        fn rotate_copy(v: &Vec4) -> Vec4 {
            return Vec4 {
                x: v.y,
                y: v.z,
                z: v.w,
                w: v.x,
            };
        }

        fn main() {
            let mut v = Vec4 { x: 10, y: 20, z: 30, w: 40 };
            // Disjoint field borrows: &mut v.x alongside &v.y
            add_scaled(&mut v.x, &v.y, 3);
            add_scaled(&mut v.z, &v.w, 2);
            // Exclusive mutable borrow & sequential reborrow
            swap_fields(&mut v);
            // sret aliasing: destination overlaps &Vec4 argument
            v = rotate_copy(&v);
            // Self-referential struct literal update
            v = Vec4 {
                x: v.w + 1,
                y: v.z + 2,
                z: v.y + 3,
                w: v.x + 4,
            };

            let r1: &Vec4 = &v;
            let r2: &Vec4 = &v;
            let sum = r1.x + r2.y + r1.z + r2.w;
            println_i64(v.x);
            println_i64(v.y);
            println_i64(v.z);
            println_i64(v.w);
            println_i64(sum);
        }
    "#;

    // Trace:
    // init: (10, 20, 30, 40)
    // add_scaled(&mut v.x, &v.y, 3): x = 10 + 60 = 70 -> (70, 20, 30, 40)
    // add_scaled(&mut v.z, &v.w, 2): z = 30 + 80 = 110 -> (70, 20, 110, 40)
    // swap_fields: (40, 110, 20, 70)
    // rotate_copy: (110, 20, 70, 40)
    // self-ref update: x=40+1=41, y=70+2=72, z=20+3=23, w=110+4=114
    // sum = 41+72+23+114 = 250
    let backends = full_language_backends();
    assert_differential_matrix(
        "aliasing_and_borrows",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        "41\n72\n23\n114\n250\n",
        "",
    );
}

// =========================================================================
// 3. Drop Order & RAII Cleanup (Box<T>, conditional/early-return/loop drops)
// =========================================================================

#[test]
fn diff_matrix_drop_order_and_raii_cleanup() {
    let src = r#"
        struct Node {
            val: Box<i64>,
            tag: i64,
        }

        fn consume_node(n: Node) -> i64 {
            return *n.val + n.tag;
        }

        fn early_exit_cleanup(trigger: bool) -> i64 {
            let a = box_new(100);
            let b = box_new(200);
            if trigger {
                // Early return must drop both `b` and `a` deterministically
                return *a + 7;
            }
            let c = box_new(300);
            return *a + *b + *c;
        }

        fn loop_cleanup(limit: i64) -> i64 {
            let mut acc: i64 = 0;
            let mut i: i64 = 0;
            while i < limit {
                let tmp = box_new(i * 5);
                i += 1;
                if i == 2 {
                    // `continue` must drop `tmp` before next iteration
                    continue;
                }
                acc += *tmp;
                if i == 5 {
                    // `break` must drop `tmp` before exiting loop
                    break;
                }
            }
            return acc;
        }

        fn main() {
            let n1 = Node { val: box_new(30), tag: 12 };
            let n2 = Node { val: box_new(50), tag: 8 };
            let r1 = consume_node(n1);
            let r2 = consume_node(n2);
            let r3 = early_exit_cleanup(true);
            let r4 = early_exit_cleanup(false);
            let r5 = loop_cleanup(10);
            println_i64(r1);
            println_i64(r2);
            println_i64(r3);
            println_i64(r4);
            println_i64(r5);
        }
    "#;

    // r1 = 42, r2 = 58, r3 = 107, r4 = 600
    // loop_cleanup(10):
    //   i=0 -> tmp=0, i=1, acc=0
    //   i=1 -> tmp=5, i=2 -> continue
    //   i=2 -> tmp=10, i=3, acc=10
    //   i=3 -> tmp=15, i=4, acc=25
    //   i=4 -> tmp=20, i=5, acc=45 -> break
    let backends = full_language_backends();
    assert_differential_matrix(
        "drop_order_and_raii_cleanup",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        "42\n58\n107\n600\n45\n",
        "",
    );
}

// =========================================================================
// 4. Closures & Function Pointers (capturing, non-capturing, HOFs, indirect calls)
// =========================================================================

#[test]
fn diff_matrix_closures_and_fn_pointers() {
    let src = r#"
        fn apply_n(mut x: i64, n: i64, f: fn(i64) -> i64) -> i64 {
            let mut i: i64 = 0;
            while i < n {
                x = f(x);
                i += 1;
            }
            return x;
        }

        fn add_three(x: i64) -> i64 {
            return x + 3;
        }

        fn double_val(x: i64) -> i64 {
            return x * 2;
        }

        fn main() {
            // Direct function pointer dispatch
            let r1 = apply_n(1, 4, add_three);
            let r2 = apply_n(1, 5, double_val);

            // Non-capturing closure passed as function pointer
            let step = |v: i64| -> i64 { v * 2 + 1 };
            let r3 = apply_n(0, 4, step);

            // Capturing closures with multiple captured variables
            let base: i64 = 10;
            let mult: i64 = 3;
            let affine = |x: i64| -> i64 { x * mult + base };
            let mut acc: i64 = 0;
            let mut i: i64 = 1;
            while i <= 4 {
                acc += affine(i);
                i += 1;
            }

            println_i64(r1);
            println_i64(r2);
            println_i64(r3);
            println_i64(acc);
        }
    "#;

    // r1 = 1 + 12 = 13
    // r2 = 32
    // r3: 0 -> 1 -> 3 -> 7 -> 15
    // acc: (1*3+10) + (2*3+10) + (3*3+10) + (4*3+10) = 13 + 16 + 19 + 22 = 70
    let backends = full_language_backends();
    assert_differential_matrix(
        "closures_and_fn_pointers",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        "13\n32\n15\n70\n",
        "",
    );
}

// =========================================================================
// 5. Generics & Monomorphization (generic structs/fns, Option/Result + ?)
// =========================================================================

#[test]
fn diff_matrix_generics_and_monomorphization() {
    let src = r#"
        struct Pair<T> {
            first: T,
            second: T,
        }

        fn swap_pair<T>(p: Pair<T>) -> Pair<T> {
            return Pair::<T> { first: p.second, second: p.first };
        }

        fn pick_first<T>(a: T, _b: T) -> T {
            return a;
        }

        fn checked_div(a: i64, b: i64) -> Result<i64, i64> {
            if b == 0 {
                return Result::Err(-99);
            }
            return Result::Ok(a / b);
        }

        fn pipeline(x: i64, y: i64) -> Result<i64, i64> {
            let q = checked_div(x, y)?;
            let r = checked_div(q + 15, 5)?;
            return Result::Ok(r * 2);
        }

        fn main() {
            let pi = swap_pair::<i64>(Pair::<i64> { first: 11, second: 29 });
            let pb = swap_pair::<bool>(Pair::<bool> { first: false, second: true });
            let pf = pick_first::<f64>(3.5, 9.25);

            let ok_v = match pipeline(50, 2) {
                Result::Ok(v) => v,
                Result::Err(e) => e,
            };
            let err_v = match pipeline(50, 0) {
                Result::Ok(v) => v,
                Result::Err(e) => e,
            };

            println_i64(pi.first);
            println_i64(pi.second);
            println_bool(pb.first);
            println_f64(pf);
            println_i64(ok_v);
            println_i64(err_v);
        }
    "#;

    // pipeline(50, 2): q=25, r=(25+15)/5=8, 8*2=16
    let backends = full_language_backends();
    assert_differential_matrix(
        "generics_and_monomorphization",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        "29\n11\ntrue\n3.500000\n16\n-99\n",
        "",
    );
}

// =========================================================================
// 6. Algebraic Effects (effect / needs / provide, shadowing & restoration)
// =========================================================================

#[test]
fn diff_matrix_algebraic_effects() {
    let src = r#"
        effect Clock {
            fn now() -> i64
        }

        effect Multiplier {
            fn scale(x: i64) -> i64
        }

        struct ConstClock {
            tick: i64,
        }

        impl Clock for ConstClock {
            fn now(&self) -> i64 {
                self.tick
            }
        }

        struct ClockedMultiplier {
            factor: i64,
        }

        impl Multiplier for ClockedMultiplier {
            fn scale(&self, x: i64) -> i64 needs Clock {
                x * self.factor + Clock::now()
            }
        }

        fn compute_sum(n: i64) -> i64 needs Multiplier {
            let mut acc: i64 = 0;
            let mut i: i64 = 1;
            while i <= n {
                acc += Multiplier::scale(i);
                i += 1;
            }
            return acc;
        }

        fn main() {
            let clk_outer = ConstClock { tick: 10 };
            let clk_inner = ConstClock { tick: 100 };
            let mult_a = ClockedMultiplier { factor: 2 };
            let mult_b = ClockedMultiplier { factor: 5 };

            provide Clock = &clk_outer {
                provide Multiplier = &mult_a {
                    let before = compute_sum(3);
                    // Nested shadowing of both effects
                    let inner = provide Clock = &clk_inner {
                        provide Multiplier = &mult_b {
                            compute_sum(2)
                        }
                    };
                    // Outer handlers must be restored cleanly after inner provide exits
                    let after = compute_sum(3);
                    println_i64(before);
                    println_i64(inner);
                    println_i64(after);
                }
            }
        }
    "#;

    // before: (1*2+10) + (2*2+10) + (3*2+10) = 12 + 14 + 16 = 42
    // inner:  (1*5+100) + (2*5+100) = 105 + 110 = 215
    // after:  42
    let backends = full_language_backends();
    assert_differential_matrix(
        "algebraic_effects",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        "42\n215\n42\n",
        "",
    );
}

// =========================================================================
// 7. Pattern Matching (nested structs/enums, or-patterns, guards, rest `..`)
// =========================================================================

#[test]
fn diff_matrix_pattern_matching() {
    let src = r#"
        struct Coord {
            x: i64,
            y: i64,
        }

        enum Command {
            Move(Coord),
            Jump { height: i64, target: Coord },
            Scale(i64),
            Reset,
        }

        fn eval_cmd(cmd: Command) -> i64 {
            match cmd {
                Command::Reset => 0,
                Command::Move(Coord { x: 0, y: 0 }) => 1,
                Command::Move(Coord { x: 0, y }) => 10 + y,
                Command::Move(Coord { x, y }) => x * 10 + y,
                Command::Jump { height, target: Coord { x, .. } } if height > 5 => height * 100 + x,
                Command::Jump { height, target: Coord { y, .. } } => height * 10 + y,
                Command::Scale(1 | 2) => 50,
                Command::Scale(n) => n * 3,
            }
        }

        fn main() {
            let a = eval_cmd(Command::Reset);
            let b = eval_cmd(Command::Move(Coord { x: 0, y: 0 }));
            let c = eval_cmd(Command::Move(Coord { x: 0, y: 9 }));
            let d = eval_cmd(Command::Move(Coord { x: 4, y: 7 }));
            let e = eval_cmd(Command::Jump { height: 8, target: Coord { x: 3, y: 99 } });
            let f = eval_cmd(Command::Jump { height: 4, target: Coord { x: 99, y: 6 } });
            let g = eval_cmd(Command::Scale(2));
            let h = eval_cmd(Command::Scale(9));
            println_i64(a + b + c + d + e + f + g + h);
            println_i64(e);
            println_i64(f);
        }
    "#;

    // a=0, b=1, c=19, d=47, e=803, f=46, g=50, h=27
    // sum = 0+1+19+47+803+46+50+27 = 993
    let backends = full_language_backends();
    assert_differential_matrix(
        "pattern_matching",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        "993\n803\n46\n",
        "",
    );
}

// =========================================================================
// 8. Integer Overflow & Edge Cases (wrapping across O0..O3, narrow/wide, shifts)
// =========================================================================

#[test]
fn diff_matrix_integer_overflow_and_edge_cases() {
    let src = r#"
        #[inline(never)]
        fn black_box(x: i64) -> i64 {
            return x;
        }

        fn main() {
            // Two's complement wrapping across i64/i32/u8/i8
            let max64: i64 = black_box(9223372036854775807);
            let min64: i64 = max64 + 1;
            let neg_min64: i64 = -min64;

            let u8_a: u8 = 250;
            let u8_b: u8 = 20;
            let u8_wrap: u8 = u8_a + u8_b;
            let u8_under: u8 = (5 as u8) - (10 as u8);

            let i32_max: i32 = 2147483647;
            let i32_min: i32 = i32_max + (1 as i32);
            let i32_half: i32 = i32_min / (2 as i32);

            let u64_zero: u64 = 0 as u64;
            let u64_max: u64 = u64_zero - (1 as u64);
            let u64_shr: u64 = u64_max >> (60 as u64);

            // Signed truncation division & remainder toward zero
            let neg_div: i64 = black_box(-19) / black_box(4);
            let neg_rem: i64 = black_box(-19) % black_box(4);

            println_i64(min64);
            println_i64(neg_min64);
            println_i64(u8_wrap as i64);
            println_i64(u8_under as i64);
            println_i64(i32_min as i64);
            println_i64(i32_half as i64);
            println_i64(u64_shr as i64);
            println_i64(neg_div);
            println_i64(neg_rem);
        }
    "#;

    let expected = concat!(
        "-9223372036854775808\n",
        "-9223372036854775808\n",
        "14\n",
        "251\n",
        "-2147483648\n",
        "-1073741824\n",
        "15\n",
        "-4\n",
        "-3\n",
    );

    let backends = full_language_backends();
    // With overflow_checks disabled, all 4 opt levels (O0..O3) must wrap identically
    assert_differential_matrix(
        "integer_overflow_wrapping_o0_to_o3",
        src,
        &backends,
        &OPT_LEVELS,
        Some(false),
        0,
        expected,
        "",
    );
    // With default release optimization levels (O1..O3), wrapping must also match identically
    assert_differential_matrix(
        "integer_overflow_release_o1_to_o3",
        src,
        &backends,
        &[1, 2, 3],
        None,
        0,
        expected,
        "",
    );
}

// =========================================================================
// 9. Structs, Enums, & Collections (nested aggregates, arrays, std::collections)
// =========================================================================

#[test]
fn diff_matrix_structs_enums_and_collections() {
    let dir = fresh_dir("diff_collections");
    let main_file = dir.join("main.ichor");
    fs::write(
        &main_file,
        r#"
import std::collections::vec;
import std::collections::hash_map;

struct Item {
    active: bool,
    code: i32,
    weight: i64,
}

enum Op {
    Add(Item),
    Remove(i64),
}

fn apply_op(v: &mut Vec, m: &mut HashMap, op: Op) -> i64 {
    match op {
        Op::Add(it) => {
            if it.active {
                let score = (it.code as i64) * 10 + it.weight;
                let _ = vec_try_push(v, score);
                let _ = hash_map_try_insert(m, it.code as i64, score);
                return score;
            }
            return 0;
        }
        Op::Remove(key) => {
            let removed = hash_map_remove(m, key);
            if removed.found {
                return removed.value;
            }
            return -1;
        }
    }
}

fn main() -> i64 {
    let mut v = vec_new();
    let mut m = hash_map_new();

    let s1 = apply_op(&mut v, &mut m, Op::Add(Item { active: true, code: 3, weight: 7 }));
    let s2 = apply_op(&mut v, &mut m, Op::Add(Item { active: false, code: 4, weight: 9 }));
    let s3 = apply_op(&mut v, &mut m, Op::Add(Item { active: true, code: 5, weight: 2 }));
    let s4 = apply_op(&mut v, &mut m, Op::Add(Item { active: true, code: 8, weight: 1 }));
    let rem = apply_op(&mut v, &mut m, Op::Remove(5));
    let miss = apply_op(&mut v, &mut m, Op::Remove(99));

    let mut vec_sum: i64 = 0;
    let mut i: i64 = 0;
    while i < vec_len(&v) {
        let g = vec_get(&v, i);
        if g.found {
            vec_sum += g.value;
        }
        i += 1;
    }

    let lookup3 = hash_map_get(&m, 3);
    let lookup5 = hash_map_get(&m, 5);

    println_i64(s1 + s2 + s3 + s4);
    println_i64(rem);
    println_i64(miss);
    println_i64(vec_sum);
    println_i64(if lookup3.found { lookup3.value } else { -1 });
    println_bool(lookup5.found);

    hash_map_free(m);
    vec_free(v);
    return 0;
}
"#,
    )
    .expect("write collections test");

    // s1=37, s2=0, s3=52, s4=81 -> sum=170
    // rem=52, miss=-1, vec_sum=37+52+81=170, lookup3=37, lookup5=false
    let backends = full_language_backends();
    assert_file_differential_matrix(
        "structs_enums_and_collections",
        &main_file,
        &backends,
        &OPT_LEVELS,
        0,
        "170\n52\n-1\n170\n37\nfalse\n",
        "",
    );
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 10. Multi-Module Programs (mod / pub / use across multiple .ichor files)
// =========================================================================

#[test]
fn diff_matrix_multimodule_program() {
    let dir = fresh_dir("diff_multimod");

    fs::write(
        dir.join("geometry.ichor"),
        r#"
pub struct Rect {
    pub w: i64,
    pub h: i64,
}

fn perimeter_factor() -> i64 {
    2
}

pub fn rect_area(r: &Rect) -> i64 {
    r.w * r.h
}

pub fn rect_perimeter(r: &Rect) -> i64 {
    perimeter_factor() * (r.w + r.h)
}
"#,
    )
    .expect("write geometry.ichor");

    fs::write(
        dir.join("metrics.ichor"),
        r#"
pub fn weighted_score(area: i64, perim: i64) -> i64 {
    let mut acc: i64 = 0;
    let mut i: i64 = 1;
    while i <= 4 {
        acc += (area + perim) * i;
        i += 1;
    }
    acc
}
"#,
    )
    .expect("write metrics.ichor");

    let main_file = dir.join("main.ichor");
    fs::write(
        &main_file,
        r#"
mod geometry;
mod metrics;

use geometry::Rect;
use geometry::rect_area;
use geometry::rect_perimeter;
use metrics::weighted_score;

fn main() -> i64 {
    let r = Rect { w: 6, h: 4 };
    let a = rect_area(&r);
    let p = rect_perimeter(&r);
    let s = weighted_score(a, p);
    println_i64(a);
    println_i64(p);
    println_i64(s);
    0
}
"#,
    )
    .expect("write main.ichor");

    // a=24, p=20, (24+20)*(1+2+3+4) = 44*10 = 440
    let backends = full_language_backends();
    assert_file_differential_matrix(
        "multimodule_program",
        &main_file,
        &backends,
        &OPT_LEVELS,
        0,
        "24\n20\n440\n",
        "",
    );
    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 11. End-to-End CLI Differential Matrix (`ichor build` across --backend & --opt)
// =========================================================================

#[test]
fn diff_matrix_cli_flags_opt0_to_opt3_across_host_backends() {
    let dir = fresh_dir("diff_cli_matrix");
    let src_file = dir.join("prog.ichor");
    fs::write(
        &src_file,
        r#"
fn sum_squares(n: i64) -> i64 {
    let mut i: i64 = 1;
    let mut acc: i64 = 0;
    while i <= n {
        acc += i * i;
        i += 1;
    }
    return acc;
}

fn main() -> i64 {
    let mut arr: [i64; 5] = [2, 4, 6, 8, 10];
    let mut s: i64 = 0;
    let mut i: i64 = 0;
    while i < 5 {
        s += arr[i];
        i += 1;
    }
    println_i64(sum_squares(10));
    println_i64(s);
    return 0;
}
"#,
    )
    .expect("write prog.ichor");

    let mut cli_backends = vec!["c", "llvm", "cranelift"];
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        cli_backends.push("native");
    }

    let mut baseline: Option<RunOutcome> = None;
    for backend in cli_backends {
        for opt in OPT_LEVELS {
            let out_bin = dir.join(format!("prog_{}_o{}", backend, opt));
            let opt_flag = format!("--opt={}", opt);
            let backend_flag = format!("--backend={}", backend);
            let build = run_ichor(
                &dir,
                &[
                    "build",
                    src_file.to_str().unwrap(),
                    &backend_flag,
                    &opt_flag,
                    "-o",
                    out_bin.to_str().unwrap(),
                ],
            );
            assert!(
                build.status.success(),
                "ichor build failed for {} {}:\nstdout:\n{}\nstderr:\n{}",
                backend_flag,
                opt_flag,
                String::from_utf8_lossy(&build.stdout),
                String::from_utf8_lossy(&build.stderr)
            );
            let run = execute_compiled_binary(&out_bin);
            let outcome = RunOutcome {
                exit_code: run.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&run.stdout).to_string(),
                stderr: String::from_utf8_lossy(&run.stderr).to_string(),
            };
            if let Some(ref base) = baseline {
                assert_eq!(
                    &outcome, base,
                    "CLI differential mismatch on {} {}",
                    backend_flag, opt_flag
                );
            } else {
                assert_eq!(outcome.exit_code, 0);
                assert_eq!(outcome.stdout, "385\n30\n");
                assert_eq!(outcome.stderr, "");
                baseline = Some(outcome);
            }
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

// =========================================================================
// 12. Float-to-Integer Casts (f32/f64 -> u8/u16/i8/i16/u32 boundary values)
// =========================================================================

#[test]
fn diff_matrix_float_to_int_casts() {
    let src = r#"
        fn f64_to_u8(x: f64) -> u8 { x as u8 }
        fn f64_to_u16(x: f64) -> u16 { x as u16 }
        fn f64_to_i8(x: f64) -> i8 { x as i8 }
        fn f64_to_i16(x: f64) -> i16 { x as i16 }
        fn f64_to_u32(x: f64) -> u32 { x as u32 }

        fn f32_to_u8(x: f32) -> u8 { x as u8 }
        fn f32_to_u16(x: f32) -> u16 { x as u16 }
        fn f32_to_i8(x: f32) -> i8 { x as i8 }
        fn f32_to_i16(x: f32) -> i16 { x as i16 }
        fn f32_to_u32(x: f32) -> u32 { x as u32 }

        fn main() -> i64 {
            // f64 -> u8 boundaries (including >= 128.0 high-bit values)
            println_i64(f64_to_u8(0.0) as i64);
            println_i64(f64_to_u8(127.0) as i64);
            println_i64(f64_to_u8(128.0) as i64);
            println_i64(f64_to_u8(200.0) as i64);
            println_i64(f64_to_u8(255.0) as i64);

            // f64 -> u16 boundaries (including >= 32768.0 high-bit values)
            println_i64(f64_to_u16(0.0) as i64);
            println_i64(f64_to_u16(32767.0) as i64);
            println_i64(f64_to_u16(32768.0) as i64);
            println_i64(f64_to_u16(40000.0) as i64);
            println_i64(f64_to_u16(65535.0) as i64);

            // f64 -> i8 boundaries
            println_i64(f64_to_i8(-128.0) as i64);
            println_i64(f64_to_i8(0.0) as i64);
            println_i64(f64_to_i8(127.0) as i64);

            // f64 -> i16 boundaries
            println_i64(f64_to_i16(-32768.0) as i64);
            println_i64(f64_to_i16(0.0) as i64);
            println_i64(f64_to_i16(32767.0) as i64);

            // f64 -> u32 boundaries
            println_i64(f64_to_u32(0.0) as i64);
            println_i64(f64_to_u32(65535.0) as i64);

            // f32 -> u8 boundaries
            println_i64(f32_to_u8(0.0 as f32) as i64);
            println_i64(f32_to_u8(127.0 as f32) as i64);
            println_i64(f32_to_u8(128.0 as f32) as i64);
            println_i64(f32_to_u8(200.0 as f32) as i64);
            println_i64(f32_to_u8(255.0 as f32) as i64);

            // f32 -> u16 boundaries
            println_i64(f32_to_u16(0.0 as f32) as i64);
            println_i64(f32_to_u16(32767.0 as f32) as i64);
            println_i64(f32_to_u16(32768.0 as f32) as i64);
            println_i64(f32_to_u16(40000.0 as f32) as i64);
            println_i64(f32_to_u16(65535.0 as f32) as i64);

            // f32 -> i8 boundaries
            println_i64(f32_to_i8(-128.0 as f32) as i64);
            println_i64(f32_to_i8(0.0 as f32) as i64);
            println_i64(f32_to_i8(127.0 as f32) as i64);

            // f32 -> i16 boundaries
            println_i64(f32_to_i16(-32768.0 as f32) as i64);
            println_i64(f32_to_i16(0.0 as f32) as i64);
            println_i64(f32_to_i16(32767.0 as f32) as i64);

            // f32 -> u32 boundaries
            println_i64(f32_to_u32(0.0 as f32) as i64);
            println_i64(f32_to_u32(65535.0 as f32) as i64);

            return 0;
        }
    "#;

    let expected = concat!(
        "0\n127\n128\n200\n255\n",
        "0\n32767\n32768\n40000\n65535\n",
        "-128\n0\n127\n",
        "-32768\n0\n32767\n",
        "0\n65535\n",
        "0\n127\n128\n200\n255\n",
        "0\n32767\n32768\n40000\n65535\n",
        "-128\n0\n127\n",
        "-32768\n0\n32767\n",
        "0\n65535\n",
    );

    let backends = full_language_backends();
    assert_differential_matrix(
        "float_to_int_casts",
        src,
        &backends,
        &OPT_LEVELS,
        None,
        0,
        expected,
        "",
    );
}

#[test]
fn cranelift_sub32_float_to_int_saturation() {
    let src = r#"
        fn f64_to_u8(x: f64) -> u8 { x as u8 }
        fn f64_to_u16(x: f64) -> u16 { x as u16 }
        fn f64_to_i8(x: f64) -> i8 { x as i8 }
        fn f64_to_i16(x: f64) -> i16 { x as i16 }
        fn f32_to_u8(x: f32) -> u8 { x as u8 }
        fn f32_to_u16(x: f32) -> u16 { x as u16 }
        fn f32_to_i8(x: f32) -> i8 { x as i8 }
        fn f32_to_i16(x: f32) -> i16 { x as i16 }

        fn main() -> i64 {
            let zero: f64 = 0.0;
            let nan64: f64 = zero / zero;
            let nan32: f32 = (0.0 as f32) / (0.0 as f32);

            // u8 saturation: negative, NaN, overflow
            println_i64(f64_to_u8(-1.0) as i64);
            println_i64(f64_to_u8(nan64) as i64);
            println_i64(f64_to_u8(300.0) as i64);
            println_i64(f32_to_u8(-5.0 as f32) as i64);
            println_i64(f32_to_u8(nan32) as i64);
            println_i64(f32_to_u8(1000.0 as f32) as i64);

            // u16 saturation: negative, NaN, overflow
            println_i64(f64_to_u16(-1.0) as i64);
            println_i64(f64_to_u16(nan64) as i64);
            println_i64(f64_to_u16(70000.0) as i64);
            println_i64(f32_to_u16(-5.0 as f32) as i64);
            println_i64(f32_to_u16(nan32) as i64);
            println_i64(f32_to_u16(100000.0 as f32) as i64);

            // i8 saturation: underflow, NaN, overflow
            println_i64(f64_to_i8(-200.0) as i64);
            println_i64(f64_to_i8(nan64) as i64);
            println_i64(f64_to_i8(200.0) as i64);
            println_i64(f32_to_i8(-500.0 as f32) as i64);
            println_i64(f32_to_i8(nan32) as i64);
            println_i64(f32_to_i8(500.0 as f32) as i64);

            // i16 saturation: underflow, NaN, overflow
            println_i64(f64_to_i16(-40000.0) as i64);
            println_i64(f64_to_i16(nan64) as i64);
            println_i64(f64_to_i16(40000.0) as i64);
            println_i64(f32_to_i16(-100000.0 as f32) as i64);
            println_i64(f32_to_i16(nan32) as i64);
            println_i64(f32_to_i16(100000.0 as f32) as i64);

            return 0;
        }
    "#;

    let expected = concat!(
        "0\n0\n255\n0\n0\n255\n",
        "0\n0\n65535\n0\n0\n65535\n",
        "-128\n0\n127\n-128\n0\n127\n",
        "-32768\n0\n32767\n-32768\n0\n32767\n",
    );

    assert_differential_matrix(
        "cranelift_sub32_float_to_int_saturation",
        src,
        &[Backend::Cranelift],
        &OPT_LEVELS,
        None,
        0,
        expected,
        "",
    );
}
