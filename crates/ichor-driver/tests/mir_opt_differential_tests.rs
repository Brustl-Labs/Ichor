mod common;

use std::process::Output;

use common::{execute_compiled_binary as execute_binary, temp_bin_path};
use ichor_driver::{
    compile_source, render_diagnostics, Backend, CompileOptions, EmitKind,
};

fn compile_and_run(
    source: &str,
    backend: Backend,
    opt_level: u8,
    overflow_checks: Option<bool>,
) -> Output {
    let bin = temp_bin_path(&format!("{:?}_o{}", backend, opt_level));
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
            "compilation failed ({:?} -O{} overflow={:?}):\n{}",
            backend,
            opt_level,
            overflow_checks,
            render_diagnostics("mir_opt_diff.ichor", source, &diags)
        );
    }
    let output = execute_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    output
}

fn assert_o0_vs_o3_equal(source: &str, backend: Backend, overflow_checks: Option<bool>) -> String {
    let out_o0 = compile_and_run(source, backend, 0, overflow_checks);
    let out_o3 = compile_and_run(source, backend, 3, overflow_checks);

    assert!(
        out_o0.status.success(),
        "{:?} -O0 failed (status={:?}): stderr={}",
        backend,
        out_o0.status,
        String::from_utf8_lossy(&out_o0.stderr)
    );
    assert!(
        out_o3.status.success(),
        "{:?} -O3 failed (status={:?}): stderr={}",
        backend,
        out_o3.status,
        String::from_utf8_lossy(&out_o3.stderr)
    );

    let stdout_o0 = String::from_utf8_lossy(&out_o0.stdout).to_string();
    let stdout_o3 = String::from_utf8_lossy(&out_o3.stdout).to_string();
    assert_eq!(
        stdout_o0, stdout_o3,
        "O0 vs O3 stdout mismatch on {:?}:\n--- O0 ---\n{}\n--- O3 ---\n{}",
        backend, stdout_o0, stdout_o3
    );
    stdout_o0
}

#[test]
fn o0_vs_o3_narrow_integer_wrapping_arithmetic_neg_div_rem_and_shifts() {
    let src = r#"
        fn main() {
            // u8 wrapping add/sub/mul, div/rem, shift
            let u8_200: u8 = 200;
            let u8_100: u8 = 100;
            let u8_add: u8 = u8_200 + u8_100;
            let u8_0: u8 = 0;
            let u8_1: u8 = 1;
            let u8_sub: u8 = u8_0 - u8_1;
            let u8_20: u8 = 20;
            let u8_mul: u8 = u8_20 * u8_20;
            let u8_255: u8 = 255;
            let u8_2: u8 = 2;
            let u8_10: u8 = 10;
            let u8_4: u8 = 4;
            let u8_div: u8 = u8_255 / u8_2;
            let u8_rem: u8 = u8_255 % u8_10;
            let u8_shl: u8 = u8_1 << u8_4;
            let u8_shr: u8 = u8_255 >> u8_1;

            // i8 wrapping add/sub/mul, neg, div/rem, shift
            let i8_max: i8 = 127;
            let i8_1: i8 = 1;
            let i8_2: i8 = 2;
            let i8_4: i8 = 4;
            let i8_7: i8 = 7;
            let i8_neg15: i8 = -15;
            let i8_min: i8 = i8_max + i8_1;
            let i8_neg_min: i8 = -i8_min;
            let i8_sub: i8 = i8_min - i8_1;
            let i8_div: i8 = i8_min / i8_2;
            let i8_rem: i8 = i8_neg15 % i8_4;
            let i8_shl: i8 = i8_1 << i8_7;
            let i8_shr: i8 = i8_min >> i8_1;

            // u16 / i16 wrapping
            let u16_max: u16 = 65535;
            let u16_0: u16 = 0;
            let u16_1: u16 = 1;
            let u16_add: u16 = u16_max + u16_1;
            let u16_sub: u16 = u16_0 - u16_1;
            let i16_max: i16 = 32767;
            let i16_1: i16 = 1;
            let i16_2: i16 = 2;
            let i16_min: i16 = i16_max + i16_1;
            let i16_neg_min: i16 = -i16_min;
            let i16_div: i16 = i16_min / i16_2;
            let i16_shr: i16 = i16_min >> i16_1;

            // i32 / u32 wrapping, neg, div/rem, shifts
            let i32_max: i32 = 2147483647;
            let i32_1: i32 = 1;
            let i32_2: i32 = 2;
            let i32_4: i32 = 4;
            let i32_31: i32 = 31;
            let i32_65536: i32 = 65536;
            let i32_neg15: i32 = -15;
            let i32_min: i32 = i32_max + i32_1;
            let i32_neg_min: i32 = -i32_min;
            let i32_mul: i32 = i32_65536 * i32_65536;
            let i32_div: i32 = i32_min / i32_2;
            let i32_rem: i32 = i32_neg15 % i32_4;
            let i32_shl: i32 = i32_1 << i32_31;
            let i32_shr: i32 = i32_min >> i32_1;
            let u32_0: u32 = 0;
            let u32_1: u32 = 1;
            let u32_2: u32 = 2;
            let u32_sub: u32 = u32_0 - u32_1;
            let u32_div: u32 = u32_sub / u32_2;
            let u32_shr: u32 = u32_sub >> u32_1;

            // Constant-folded comparisons on wrapped narrow values
            let u8_44: u8 = 44;
            let i32_0: i32 = 0;
            let cmp_u8: bool = (u8_200 + u8_100) == u8_44;
            let cmp_i32: bool = (i32_max + i32_1) < i32_0;
            let cmp_neg: bool = (-i32_min) == i32_min;

            println_i64(u8_add as i64);
            println_i64(u8_sub as i64);
            println_i64(u8_mul as i64);
            println_i64(u8_div as i64);
            println_i64(u8_rem as i64);
            println_i64(u8_shl as i64);
            println_i64(u8_shr as i64);

            println_i64(i8_min as i64);
            println_i64(i8_neg_min as i64);
            println_i64(i8_sub as i64);
            println_i64(i8_div as i64);
            println_i64(i8_rem as i64);
            println_i64(i8_shl as i64);
            println_i64(i8_shr as i64);

            println_i64(u16_add as i64);
            println_i64(u16_sub as i64);
            println_i64(i16_min as i64);
            println_i64(i16_neg_min as i64);
            println_i64(i16_div as i64);
            println_i64(i16_shr as i64);

            println_i64(i32_min as i64);
            println_i64(i32_neg_min as i64);
            println_i64(i32_mul as i64);
            println_i64(i32_div as i64);
            println_i64(i32_rem as i64);
            println_i64(i32_shl as i64);
            println_i64(i32_shr as i64);
            println_i64(u32_sub as i64);
            println_i64(u32_div as i64);
            println_i64(u32_shr as i64);

            println_bool(cmp_u8);
            println_bool(cmp_i32);
            println_bool(cmp_neg);
        }
    "#;

    let expected = [
        "44",
        "255",
        "144",
        "127",
        "5",
        "16",
        "127",
        "-128",
        "-128",
        "127",
        "-64",
        "-3",
        "-128",
        "-64",
        "0",
        "65535",
        "-32768",
        "-32768",
        "-16384",
        "-16384",
        "-2147483648",
        "-2147483648",
        "0",
        "-1073741824",
        "-3",
        "-2147483648",
        "-1073741824",
        "4294967295",
        "2147483647",
        "2147483647",
        "true",
        "true",
        "true",
        "",
    ]
    .join("\n");

    for backend in [Backend::Cranelift, Backend::Llvm] {
        let out = assert_o0_vs_o3_equal(src, backend, Some(false));
        assert_eq!(out, expected, "unexpected output on {:?}", backend);
    }
}

#[test]
fn o0_vs_o3_i32_shift_masking_on_cranelift() {
    // Cranelift masks shift amounts modulo bit width (32 for i32, 8 for u8); MIR constant folding must match.
    let src = r#"
        fn main() {
            let i32_1: i32 = 1;
            let i32_32: i32 = 32;
            let i32_33: i32 = 33;
            let u8_1: u8 = 1;
            let u8_8: u8 = 8;
            let u8_128: u8 = 128;
            let a: i32 = i32_1 << i32_32;
            let b: i32 = i32_1 << i32_33;
            let c: u8 = u8_1 << u8_8;
            let d: u8 = u8_128 >> u8_8;
            println_i64(a as i64);
            println_i64(b as i64);
            println_i64(c as i64);
            println_i64(d as i64);
        }
    "#;
    let out = assert_o0_vs_o3_equal(src, Backend::Cranelift, Some(false));
    assert_eq!(out, "1\n2\n1\n128\n");
}

#[test]
fn emitted_mir_normalizes_narrow_constant_folding() {
    let src = r#"
        fn add_u8() -> u8 {
            let a: u8 = 200;
            let b: u8 = 100;
            return a + b;
        }
        fn main() {
            println_i64(add_u8() as i64);
        }
    "#;
    let opts = CompileOptions {
        backend: Backend::Cranelift,
        opt_level: 3,
        emit: EmitKind::Mir,
        overflow_checks: Some(false),
        ..Default::default()
    };
    let res = compile_source(src, &opts).expect("MIR emission should succeed");
    let mir_text = res.emitted_text.expect("expected emitted MIR");
    assert!(
        !mir_text.contains("300"),
        "emitted MIR must not contain out-of-range u8 constant 300:\n{}",
        mir_text
    );
    assert!(
        mir_text.contains("44"),
        "emitted MIR should fold 200u8 + 100u8 to 44:\n{}",
        mir_text
    );
}

#[test]
fn o3_with_overflow_checks_traps_on_narrow_overflow_and_signed_min_div() {
    let overflow_u8 = r#"
        fn main() {
            let a: u8 = 200;
            let b: u8 = 100;
            let x: u8 = a + b;
            println_i64(x as i64);
        }
    "#;
    let neg_i32_min = r#"
        fn main() {
            let a: i32 = -2147483647;
            let b: i32 = 1;
            let m: i32 = a - b;
            let n: i32 = -m;
            println_i64(n as i64);
        }
    "#;
    let div_i32_min = r#"
        fn main() {
            let a: i32 = -2147483647;
            let b: i32 = 1;
            let neg1: i32 = -1;
            let m: i32 = a - b;
            let q: i32 = m / neg1;
            println_i64(q as i64);
        }
    "#;

    for (label, src) in [
        ("u8_overflow", overflow_u8),
        ("neg_i32_min", neg_i32_min),
        ("div_i32_min", div_i32_min),
    ] {
        let out = compile_and_run(src, Backend::Cranelift, 3, Some(true));
        assert!(
            !out.status.success(),
            "expected {} to trap at -O3 with overflow_checks=true, but exited with {:?}",
            label,
            out.status
        );
    }
}

#[test]
fn o0_vs_o3_ssa_sccp_gvn_swap_cycle_and_narrow_scalars() {
    let src = r#"
        fn add_branch(a: i64, b: i64) -> i64 {
            if a > 0 {
                return a + b;
            } else {
                return b - a;
            }
        }

        fn gvn_expr(x: i64, y: i64) -> i64 {
            let a = x * y + 7;
            let b = x * y + 7;
            let c = y * x + 7;
            let d = add_branch(10, 5);
            return a + b + c + d;
        }

        fn fib_swap(n: i64) -> i64 {
            let mut a: i64 = 0;
            let mut b: i64 = 1;
            let mut i: i64 = 0;
            while i < n {
                let next = a + b;
                a = b;
                b = next;
                i += 1;
            }
            return a;
        }

        fn main() {
            // GVN + inlined cross-block constant folding
            let r1 = gvn_expr(3, 4);
            println_i64(r1);

            // Cross-block constant propagation into loop + dead branch pruning
            let limit: i64 = 10;
            let flag: i64 = 1;
            let mut sum: i64 = 0;
            let mut i: i64 = 0;
            while i < limit {
                if flag == 1 {
                    sum += i + limit;
                } else {
                    sum += 999999;
                }
                i += 1;
            }
            println_i64(sum);

            // Loop phi swap cycle / lost-copy stress test
            println_i64(fib_swap(12));
        }
    "#;

    let expected = "72\n145\n144\n";
    for backend in [Backend::Cranelift, Backend::Llvm, Backend::Native, Backend::C] {
        for overflow_checks in [Some(false), Some(true)] {
            let out = assert_o0_vs_o3_equal(src, backend, overflow_checks);
            assert_eq!(
                out, expected,
                "unexpected output on {:?} overflow={:?}",
                backend, overflow_checks
            );
        }
    }
}

#[test]
fn o0_vs_o3_binary_float_constant_folding_and_narrow_scalars() {
    let src = r#"
        fn inc_u8(x: u8) -> u8 {
            return x + 1;
        }

        fn add_f32(a: f32, b: f32) -> f32 {
            return a + b;
        }

        fn main() {
            let a: u8 = inc_u8(41);
            let b: i8 = 10 + 20;
            let c: i16 = 100 + 200;
            let d: u16 = 300 + 400;
            let e: u32 = 1000 + 2000;
            let f: f32 = add_f32(1.5, 2.5);
            let g: f64 = (3.25 * 4.0) - (1.5 / 0.5);
            println_i64(a as i64 + b as i64 + c as i64 + d as i64 + e as i64 + f as i64 + g as i64);
        }
    "#;

    let expected = "4086\n";
    for backend in [Backend::Cranelift, Backend::Llvm, Backend::C] {
        for overflow_checks in [Some(false), Some(true)] {
            let out = assert_o0_vs_o3_equal(src, backend, overflow_checks);
            assert_eq!(
                out, expected,
                "unexpected output on {:?} overflow={:?}",
                backend, overflow_checks
            );
        }
    }
}

#[test]
fn o0_vs_o3_sret_aliasing_and_self_referential_aggregates() {
    let src = r#"
        struct Six {
            a: i64,
            b: i64,
            c: i64,
            d: i64,
            e: i64,
            f: i64,
        }

        struct RevErr {
            code: i64,
        }

        enum RevRes {
            Ok(Six),
            Err(RevErr),
        }

        fn rev(s: &Six) -> Six {
            return Six {
                a: s.f,
                b: s.e,
                c: s.d,
                d: s.c,
                e: s.b,
                f: s.a,
            };
        }

        fn rev_val(s: Six) -> Six {
            return Six {
                a: s.f,
                b: s.e,
                c: s.d,
                d: s.c,
                e: s.b,
                f: s.a,
            };
        }

        fn rev_fallible(s: &Six, fail_flag: bool) -> Six fails RevErr {
            if fail_flag {
                let err_res = RevRes::Err(RevErr { code: 77 });
                let _v = err_res?;
            }
            return Six {
                a: s.f,
                b: s.e,
                c: s.d,
                d: s.c,
                e: s.b,
                f: s.a,
            };
        }

        fn print_six(s: &Six) {
            println_i64(s.a);
            println_i64(s.b);
            println_i64(s.c);
            println_i64(s.d);
            println_i64(s.e);
            println_i64(s.f);
        }

        fn main() {
            // 1. Address-taken sret aliasing: x = rev(&x)
            let mut x = Six { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6 };
            x = rev(&x);
            assert_eq(x.a, 6);
            assert_eq(x.f, 1);
            print_six(&x);

            // 2. By-value sret aliasing: y = rev_val(y)
            let mut y = Six { a: 10, b: 20, c: 30, d: 40, e: 50, f: 60 };
            y = rev_val(y);
            assert_eq(y.a, 60);
            assert_eq(y.f, 10);
            print_six(&y);

            // 3. `fails` function returning tagged Result struct into aliased destination
            let mut z = Six { a: 11, b: 22, c: 33, d: 44, e: 55, f: 66 };
            z = try {
                rev_fallible(&z, false)?
            } catch (_e) {
                Six { a: 0, b: 0, c: 0, d: 0, e: 0, f: 0 }
            };
            assert_eq(z.a, 66);
            assert_eq(z.f, 11);
            print_six(&z);

            // 4. Indirect aggregate calls through function pointers (by ref and by value)
            let fp_ref: fn(&Six) -> Six = rev;
            let mut r1 = Six { a: 2, b: 4, c: 6, d: 8, e: 10, f: 12 };
            r1 = fp_ref(&r1);
            assert_eq(r1.a, 12);
            assert_eq(r1.f, 2);
            print_six(&r1);

            let fp_val: fn(Six) -> Six = rev_val;
            let mut r2 = Six { a: 3, b: 6, c: 9, d: 12, e: 15, f: 18 };
            r2 = fp_val(r2);
            assert_eq(r2.a, 18);
            assert_eq(r2.f, 3);
            print_six(&r2);

            // 5. Self-referential struct initializer
            let mut s = Six { a: 101, b: 102, c: 103, d: 104, e: 105, f: 106 };
            s = Six {
                a: s.f,
                b: s.e,
                c: s.d,
                d: s.c,
                e: s.b,
                f: s.a,
            };
            assert_eq(s.a, 106);
            assert_eq(s.f, 101);
            print_six(&s);

            // 6. Self-referential array initializer and array repeat
            let mut arr: [i64; 4] = [7, 8, 9, 10];
            arr = [arr[3], arr[2], arr[1], arr[0]];
            assert_eq(arr[0], 10);
            assert_eq(arr[1], 9);
            assert_eq(arr[2], 8);
            assert_eq(arr[3], 7);
            println_i64(arr[0]);
            println_i64(arr[1]);
            println_i64(arr[2]);
            println_i64(arr[3]);

            let mut rep: [i64; 4] = [100, 200, 300, 400];
            rep = [rep[2]; 4];
            assert_eq(rep[0], 300);
            assert_eq(rep[1], 300);
            assert_eq(rep[2], 300);
            assert_eq(rep[3], 300);
            println_i64(rep[0]);
            println_i64(rep[3]);
        }
    "#;

    let expected = [
        "6", "5", "4", "3", "2", "1",
        "60", "50", "40", "30", "20", "10",
        "66", "55", "44", "33", "22", "11",
        "12", "10", "8", "6", "4", "2",
        "18", "15", "12", "9", "6", "3",
        "106", "105", "104", "103", "102", "101",
        "10", "9", "8", "7",
        "300", "300",
        "",
    ]
    .join("\n");

    for backend in [Backend::Cranelift, Backend::Llvm, Backend::C] {
        let out = assert_o0_vs_o3_equal(src, backend, Some(false));
        assert_eq!(out, expected, "unexpected output on {:?}", backend);
    }
}
