mod common;

use std::path::Path;
use std::process::Command;

use common::{execute_compiled_binary, temp_bin_path};
use ichor_driver::{
    compile_source, load_source_file, render_diagnostics, Backend, CompileOptions, EmitKind,
    LtoMode,
};

fn compile_and_run_with(
    source: &str,
    backend: Backend,
    opt_level: u8,
    lto: LtoMode,
) -> (i32, String) {
    let bin = temp_bin_path(&format!("{:?}", backend));
    let opts = CompileOptions {
        backend,
        opt_level,
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        cache_dir: None,
        lto,
        ..Default::default()
    };
    let res = compile_source(source, &opts);
    if let Err(diags) = res {
        panic!(
            "compilation failed ({:?} -O{}):\n{}",
            backend,
            opt_level,
            render_diagnostics("diff.ichor", source, &diags)
        );
    }
    let output = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    (code, stdout)
}

/// Differential test oracle: compiles and runs `source` on BOTH the Cranelift dev backend
/// and the LLVM IR release backend, asserting identical exit codes and stdout.
fn assert_differential(source: &str, expected_code: i32, expected_stdout: &str) {
    let (clif_code, clif_out) =
        compile_and_run_with(source, Backend::Cranelift, 0, LtoMode::None);
    let (llvm_code, llvm_out) = compile_and_run_with(source, Backend::Llvm, 3, LtoMode::None);

    assert_eq!(
        clif_code, llvm_code,
        "exit code mismatch between Cranelift ({}) and LLVM ({})",
        clif_code, llvm_code
    );
    assert_eq!(
        clif_out, llvm_out,
        "stdout mismatch between Cranelift and LLVM:\n--- Cranelift ---\n{}\n--- LLVM ---\n{}",
        clif_out, llvm_out
    );
    assert_eq!(clif_code, expected_code, "unexpected exit code");
    assert_eq!(clif_out, expected_stdout, "unexpected stdout");
}

#[test]
fn diff_arithmetic_wrapping_and_bitwise() {
    let src = r#"
        fn main() {
            let a: i64 = 10 + 20 * 3;
            let b: i64 = (100 - 40) / 5;
            let c: i64 = 17 % 5;
            let d: i64 = -42;
            // Two's complement wrapping overflow must match identically across Cranelift & LLVM
            let max_i64: i64 = 9223372036854775807;
            let wrapped: i64 = max_i64 + 1;
            let bw: i64 = ((255 & 15) | 48) ^ 5;
            let sh: i64 = (1 << 10) >> 3;
            println_i64(a);
            println_i64(b);
            println_i64(c);
            println_i64(d);
            println_i64(wrapped);
            println_i64(bw);
            println_i64(sh);
            println_bool(a > b && c == 2);
            println_bool(!(a < b));
        }
    "#;
    // Release builds (--opt >= 1) define two's-complement wrapping overflow identically across backends.
    let (clif_code, clif_out) =
        compile_and_run_with(src, Backend::Cranelift, 2, LtoMode::None);
    let (llvm_code, llvm_out) = compile_and_run_with(src, Backend::Llvm, 3, LtoMode::None);
    assert_eq!(clif_code, 0);
    assert_eq!(llvm_code, 0);
    assert_eq!(clif_out, llvm_out);
    assert_eq!(
        clif_out,
        "70\n12\n2\n-42\n-9223372036854775808\n58\n128\ntrue\ntrue\n"
    );
}

#[test]
fn diff_i32_u64_f64_and_casts() {
    let src = r#"
        fn main() {
            let x: i32 = -15;
            let y: i32 = 4;
            let z: i64 = (x / y) as i64;
            let u1: u64 = 100 as u64;
            let u2: u64 = 7 as u64;
            let urem: i64 = (u1 % u2) as i64;
            let f1: f64 = 2.5;
            let f2: f64 = 4.0;
            let prod: f64 = f1 * f2 + 0.5;
            println_i64(z);
            println_i64(urem);
            println_f64(prod);
            println_i64(prod as i64);
            println_bool(f1 < f2);
        }
    "#;
    assert_differential(src, 0, "-3\n2\n10.500000\n10\ntrue\n");
}

#[test]
fn diff_control_flow_recursion_and_many_args() {
    let src = r#"
        fn fib(n: i64) -> i64 {
            if n <= 1 {
                return n;
            }
            return fib(n - 1) + fib(n - 2);
        }
        fn sum8(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64 {
            return a + b + c + d + e + f + g + h;
        }
        fn main() -> i64 {
            let mut i = 0;
            let mut acc = 0;
            while i < 20 {
                i += 1;
                if i % 2 == 0 {
                    continue;
                }
                if i > 11 {
                    break;
                }
                acc += i;
            }
            println_i64(fib(18));
            println_i64(sum8(1, 2, 3, 4, 5, 6, 7, 8));
            println_i64(acc);
            return 7;
        }
    "#;
    assert_differential(src, 7, "2584\n36\n36\n");
}

#[test]
fn diff_structs_by_value_and_ref_and_layout() {
    let src = r#"
        struct Mixed {
            flag: bool,
            small: i32,
            big: i64,
            val: f64,
        }
        fn make_mixed(b: bool, s: i32, g: i64, v: f64) -> Mixed {
            return Mixed { flag: b, small: s, big: g, val: v };
        }
        fn mutate(m: &mut Mixed) {
            m.small = m.small + 10;
            m.big = m.big * 2;
            m.val = m.val + 1.5;
        }
        fn consume(m: Mixed) -> i64 {
            return (m.small as i64) + m.big + (m.val as i64);
        }
        fn main() {
            let mut m = make_mixed(true, 5, 100, 2.5);
            mutate(&mut m);
            println_bool(m.flag);
            println_i64(consume(m));
        }
    "#;
    assert_differential(src, 0, "true\n219\n");
}

#[test]
fn diff_arrays_and_sieve() {
    let src = r#"
        fn fill_and_sum(arr: &mut [i64; 16]) -> i64 {
            let mut i = 0;
            while i < 16 {
                arr[i] = i * i;
                i += 1;
            }
            let mut s = 0;
            let mut j = 0;
            while j < 16 {
                s += arr[j];
                j += 1;
            }
            return s;
        }
        fn main() {
            let mut data: [i64; 16] = [0; 16];
            let sum = fill_and_sum(&mut data);
            let lit: [i64; 4] = [10, 20, 30, 40];
            println_i64(sum);
            println_i64(lit[0] + lit[3]);
        }
    "#;
    assert_differential(src, 0, "1240\n50\n");
}

#[test]
fn diff_box_ownership_and_nested_raii_drop() {
    let src = r#"
        struct Holder {
            inner: Box<i64>,
            tag: i64,
        }
        fn take_holder(h: Holder) -> i64 {
            return *h.inner + h.tag;
        }
        fn main() {
            let mut b = box_new(41);
            *b = *b + 1;
            let h = Holder { inner: b, tag: 58 };
            let res = take_holder(h);
            println_i64(res);
        }
    "#;
    assert_differential(src, 0, "100\n");
}

#[test]
fn diff_examples_and_vec_fma_benchmark() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    for rel in [
        "examples/hello.ichor",
        "examples/ownership.ichor",
        "examples/sieve.ichor",
        "benchmarks/workloads/vec_fma.ichor",
    ] {
        let path = workspace_root.join(rel);
        let src = load_source_file(&path).expect("load .ichor source");
        let (clif_code, clif_out) =
            compile_and_run_with(&src, Backend::Cranelift, 0, LtoMode::None);
        let (llvm_code, llvm_out) = compile_and_run_with(&src, Backend::Llvm, 3, LtoMode::None);
        assert_eq!(clif_code, 0, "Cranelift failed on {}", rel);
        assert_eq!(llvm_code, 0, "LLVM failed on {}", rel);
        assert_eq!(
            clif_out, llvm_out,
            "differential output mismatch on {}",
            rel
        );
    }
}

#[test]
fn test_llvm_ir_emits_required_metadata_and_thinlto() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let src = load_source_file(&workspace_root.join("benchmarks/workloads/vec_fma.ichor"))
        .expect("load vec_fma.ichor");

    let ir_res = compile_source(
        &src,
        &CompileOptions {
            emit: EmitKind::LlvmIr,
            ..Default::default()
        },
    )
    .expect("emit LLVM IR");
    let ir = ir_res.emitted_text.expect("LLVM IR text");

    assert!(ir.contains("noalias"), "expected `noalias` in LLVM IR");
    assert!(ir.contains("noundef"), "expected `noundef` in LLVM IR");
    assert!(
        ir.contains("dereferenceable("),
        "expected `dereferenceable` in LLVM IR"
    );
    assert!(
        ir.contains("getelementptr inbounds"),
        "expected `getelementptr inbounds` in LLVM IR"
    );
    assert!(
        !ir.contains("!llvm.loop") && !ir.contains("llvm.loop.vectorize.enable"),
        "expected LLVM IR to omit hardcoded !llvm.loop vectorization metadata"
    );

    // Also verify ThinLTO compilation succeeds on host clang 18.1.3
    let (code, out) = compile_and_run_with(&src, Backend::Llvm, 3, LtoMode::Thin);
    assert_eq!(code, 0);
    assert!(!out.trim().is_empty());
}

#[test]
fn test_cranelift_emits_valid_x86_64_elf_object() {
    let src = "fn add(a: i64, b: i64) -> i64 { return a + b; }\nfn main() { println_i64(add(2, 3)); }\n";
    let tokens = ichor_lexer::lex(src).unwrap();
    let ast = ichor_parser::parse(&tokens).unwrap();
    let typed = ichor_typeck::check_program(&ast).unwrap();
    let mir = ichor_mir::lower_program(&ast, &typed);

    let obj = ichor_codegen::cranelift_backend::compile_to_object(&mir, 0, true)
        .expect("Cranelift object compilation");
    // Verify ELF64 relocatable object magic, class=64-bit, type=ET_REL(1), machine=EM_X86_64(62)
    assert!(obj.len() > 64);
    assert_eq!(&obj[0..4], b"\x7fELF");
    assert_eq!(obj[4], 2, "expected ELF64");
    assert_eq!(u16::from_le_bytes([obj[16], obj[17]]), 1, "expected ET_REL");
    assert_eq!(
        u16::from_le_bytes([obj[18], obj[19]]),
        62,
        "expected EM_X86_64"
    );
}

#[test]
fn test_llvm_release_assembly_contains_avx2_and_fma() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let vec_fma_src = load_source_file(&workspace_root.join("benchmarks/workloads/vec_fma.ichor"))
        .expect("load vec_fma.ichor");

    let bench_bin = temp_bin_path("avx2_strict");
    let bench_opts = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 3,
        emit: EmitKind::Binary,
        output_path: Some(bench_bin.clone()),
        ..Default::default()
    };
    compile_source(&vec_fma_src, &bench_opts).expect("LLVM release build of vec_fma.ichor");

    let bench_objdump = Command::new("objdump")
        .arg("-d")
        .arg(&bench_bin)
        .output()
        .expect("run objdump -d on vec_fma");
    let _ = std::fs::remove_file(&bench_bin);
    assert!(bench_objdump.status.success(), "objdump failed");

    let bench_disasm = String::from_utf8_lossy(&bench_objdump.stdout);
    let bench_has_wide_simd = bench_disasm.contains("%ymm") || bench_disasm.contains("%zmm");
    assert!(
        bench_has_wide_simd,
        "expected AVX2/AVX-512 (`%ymm` or `%zmm`) vector instructions in vec_fma.ichor LLVM release binary"
    );

    // Benchmarks use strict IEEE-754 arithmetic for cross-language parity with Rust;
    // verify FMA (`vfmadd*`) contraction explicitly on a `#[fast_math]` kernel.
    let fast_math_src = r#"
#[fast_math]
#[inline(never)]
fn fma_accum(a: &[f64; 4096], b: &[f64; 4096], out: &mut [f64; 4096], scale: f64) {
    let mut i = 0;
    while i < 4096 {
        out[i] = out[i] + a[i] * b[i] * scale;
        i += 1;
    }
}

fn main() {
    let mut a = [1.25; 4096];
    let mut b = [2.5; 4096];
    let mut c = [0.0; 4096];
    fma_accum(&a, &b, &mut c, 0.125);
    println_i64(c[0] as i64);
}
"#;
    let fma_bin = temp_bin_path("avx2_fma");
    let fma_opts = CompileOptions {
        backend: Backend::Llvm,
        opt_level: 3,
        emit: EmitKind::Binary,
        output_path: Some(fma_bin.clone()),
        ..Default::default()
    };
    compile_source(fast_math_src, &fma_opts).expect("LLVM release build of #[fast_math] FMA kernel");

    let fma_objdump = Command::new("objdump")
        .arg("-d")
        .arg(&fma_bin)
        .output()
        .expect("run objdump -d on #[fast_math] FMA kernel");
    let _ = std::fs::remove_file(&fma_bin);
    assert!(fma_objdump.status.success(), "objdump failed");

    let disasm = String::from_utf8_lossy(&fma_objdump.stdout);
    let has_wide_simd = disasm.contains("%ymm") || disasm.contains("%zmm");
    let has_fma = disasm.contains("vfmadd");
    assert!(
        has_wide_simd,
        "expected AVX2/AVX-512 (`%ymm` or `%zmm`) vector instructions in LLVM release binary"
    );
    assert!(
        has_fma,
        "expected FMA `vfmadd*` instructions in LLVM release binary"
    );
}

#[test]
fn diff_float_rem_f32_and_f64_across_backends() {
    let src = r#"
        #[inline(never)]
        fn rem_f64(a: f64, b: f64) -> f64 {
            return a % b;
        }

        #[inline(never)]
        fn rem_f32(a: f32, b: f32) -> f32 {
            return a % b;
        }

        fn main() {
            // Positive operands (both constant and runtime call)
            let p64: f64 = 7.5 % 2.0;
            let p32: f32 = (7.5 as f32) % (2.0 as f32);
            println_f64(p64);
            println_f32(p32);

            // Negative dividend and divisor preserve dividend sign per IEEE 754 / fmod
            println_f64(rem_f64(-7.5, 2.0));
            println_f64(rem_f64(7.5, -2.0));
            println_f64(rem_f64(-7.5, -2.0));

            println_f32(rem_f32(-7.5 as f32, 2.0 as f32));
            println_f32(rem_f32(7.5 as f32, -2.0 as f32));
            println_f32(rem_f32(-7.5 as f32, -2.0 as f32));

            // Zero dividend
            println_f64(rem_f64(0.0, 2.5));
            println_f32(rem_f32(0.0 as f32, 2.5 as f32));

            // Zero divisor produces NaN (NaN == NaN is false)
            let nan64: f64 = rem_f64(7.5, 0.0);
            let nan32: f32 = rem_f32(7.5 as f32, 0.0 as f32);
            println_bool(!(nan64 == nan64));
            println_bool(!(nan32 == nan32));
        }
    "#;

    let expected_stdout = concat!(
        "1.500000\n",
        "1.500000\n",
        "-1.500000\n",
        "1.500000\n",
        "-1.500000\n",
        "-1.500000\n",
        "1.500000\n",
        "-1.500000\n",
        "0.000000\n",
        "0.000000\n",
        "true\n",
        "true\n",
    );

    let (clif_code, clif_out) =
        compile_and_run_with(src, Backend::Cranelift, 0, LtoMode::None);
    let (llvm_code, llvm_out) =
        compile_and_run_with(src, Backend::Llvm, 3, LtoMode::None);
    let (c_code, c_out) =
        compile_and_run_with(src, Backend::C, 2, LtoMode::None);

    assert_eq!(clif_code, 0, "Cranelift exit code");
    assert_eq!(llvm_code, 0, "LLVM exit code");
    assert_eq!(c_code, 0, "C exit code");

    assert_eq!(
        clif_out, llvm_out,
        "stdout mismatch between Cranelift and LLVM:\n--- Cranelift ---\n{}\n--- LLVM ---\n{}",
        clif_out, llvm_out
    );
    assert_eq!(
        c_out, llvm_out,
        "stdout mismatch between C and LLVM:\n--- C ---\n{}\n--- LLVM ---\n{}",
        c_out, llvm_out
    );
    assert_eq!(clif_out, expected_stdout, "unexpected float rem stdout");
}

#[test]
fn diff_top_level_const_items_across_all_backends() {
    let src = r#"
        const MAGIC: i64 = 42;
        const NEG_OFFSET: i64 = -7;
        const PI_APPROX: f64 = 3.5;
        const ENABLED: bool = true;

        fn main() {
            println_i64(MAGIC);
            println_i64(MAGIC + NEG_OFFSET);
            println_f64(PI_APPROX);
            println_bool(ENABLED);
        }
    "#;

    let expected_stdout = "42\n35\n3.500000\ntrue\n";

    for (backend, opt_level) in [
        (Backend::Auto, 0),
        (Backend::Cranelift, 0),
        (Backend::Llvm, 3),
        (Backend::C, 2),
    ] {
        let (code, stdout) = compile_and_run_with(src, backend, opt_level, LtoMode::None);
        assert_eq!(code, 0, "unexpected exit code on {:?}", backend);
        assert_eq!(stdout, expected_stdout, "unexpected stdout on {:?}", backend);
    }
}

#[test]
fn diff_integer_unary_not_across_all_backends() {
    let src = r#"
        fn not_i32(x: i32) -> i32 {
            return !x;
        }

        fn not_u32(x: u32) -> u32 {
            return !x;
        }

        fn not_i64(x: i64) -> i64 {
            return !x;
        }

        fn not_u64(x: u64) -> u64 {
            return !x;
        }

        fn not_bool(x: bool) -> bool {
            return !x;
        }

        fn main() {
            println_i64(not_i64(4294967296) as i64);
            println_i64(!(4294967296 as i64));
            println_i64(not_i32(0) as i64);
            println_i64(not_i32(42) as i64);
            println_i64((!(42 as i32)) as i64);
            println_i64(not_u32(0) as i64);
            println_i64(not_u32(1) as i64);
            println_i64((!(0 as u32)) as i64);
            println_i64(not_u64(0) as i64);
            println_i64(not_u64(4294967296) as i64);
            println_i64((!(4294967296 as u64)) as i64);
            println_bool(not_bool(true));
            println_bool(not_bool(false));
            println_bool(!true);
            println_bool(!false);
        }
    "#;

    let expected_stdout = "\
-4294967297
-4294967297
-1
-43
-43
4294967295
4294967294
4294967295
-1
-4294967297
-4294967297
false
true
false
true
";

    for (backend, opt_level) in [
        (Backend::Auto, 0),
        (Backend::Cranelift, 0),
        (Backend::Llvm, 0),
        (Backend::Llvm, 3),
        (Backend::C, 0),
        (Backend::C, 2),
    ] {
        let (code, stdout) = compile_and_run_with(src, backend, opt_level, LtoMode::None);
        assert_eq!(code, 0, "unexpected exit code on {:?} -O{}", backend, opt_level);
        assert_eq!(
            stdout, expected_stdout,
            "unexpected stdout on {:?} -O{}",
            backend, opt_level
        );
    }
}

#[test]
fn diff_narrow_integer_unary_not_across_backends() {
    let src = r#"
        fn not_i8(x: i8) -> i8 { return !x; }
        fn not_u8(x: u8) -> u8 { return !x; }
        fn not_i16(x: i16) -> i16 { return !x; }
        fn not_u16(x: u16) -> u16 { return !x; }

        fn main() {
            println_i64(not_i8(0) as i64);
            println_i64(not_i8(5) as i64);
            println_i64((!(5 as i8)) as i64);
            println_i64(not_u8(0) as i64);
            println_i64(not_u8(5) as i64);
            println_i64((!(5 as u8)) as i64);
            println_i64(not_i16(0) as i64);
            println_i64(not_i16(258) as i64);
            println_i64((!(258 as i16)) as i64);
            println_i64(not_u16(0) as i64);
            println_i64(not_u16(258) as i64);
            println_i64((!(258 as u16)) as i64);
        }
    "#;

    let expected_stdout = "\
-1
-6
-6
255
250
250
-1
-259
-259
65535
65277
65277
";

    for (backend, opt_level) in [
        (Backend::Cranelift, 0),
        (Backend::Llvm, 0),
        (Backend::Llvm, 3),
        (Backend::C, 0),
        (Backend::C, 2),
    ] {
        let (code, stdout) = compile_and_run_with(src, backend, opt_level, LtoMode::None);
        assert_eq!(code, 0, "unexpected exit code on {:?} -O{}", backend, opt_level);
        assert_eq!(
            stdout, expected_stdout,
            "unexpected stdout on {:?} -O{}",
            backend, opt_level
        );
    }
}

#[test]
fn diff_simd_unary_not_across_backends() {
    let src = r#"
        fn main() {
            let v = Simd<i32, 4>::from_array([0, 1, -1, 42]);
            let nv = !v;
            let bv = ~v;
            let na = simd_to_array(nv);
            let ba = simd_to_array(bv);
            println_i64(na[0] as i64);
            println_i64(na[1] as i64);
            println_i64(na[2] as i64);
            println_i64(na[3] as i64);
            println_i64(ba[0] as i64);
            println_i64(ba[1] as i64);
            println_i64(ba[2] as i64);
            println_i64(ba[3] as i64);

            let mask = simd_gt(v, Simd<i32, 4>::splat(0));
            let inv_mask = !mask;
            let sel = simd_select(inv_mask, Simd<i32, 4>::splat(10), Simd<i32, 4>::splat(20));
            let sa = simd_to_array(sel);
            println_i64(sa[0] as i64);
            println_i64(sa[1] as i64);
            println_i64(sa[2] as i64);
            println_i64(sa[3] as i64);
        }
    "#;

    let expected_stdout = "\
-1
-2
0
-43
-1
-2
0
-43
10
20
10
20
";

    for (backend, opt_level) in [
        (Backend::Llvm, 0),
        (Backend::Llvm, 3),
        (Backend::C, 0),
        (Backend::C, 2),
    ] {
        let (code, stdout) = compile_and_run_with(src, backend, opt_level, LtoMode::None);
        assert_eq!(code, 0, "unexpected exit code on {:?} -O{}", backend, opt_level);
        assert_eq!(
            stdout, expected_stdout,
            "unexpected stdout on {:?} -O{}",
            backend, opt_level
        );
    }
}

#[test]
fn diff_scalar_and_simd_float_inequality_nan_ieee754_across_backends() {
    let scalar_src = r#"
        fn cmp_f64_ne(a: f64, b: f64) -> bool {
            return a != b;
        }
        fn cmp_f64_eq(a: f64, b: f64) -> bool {
            return a == b;
        }
        fn cmp_f32_ne(a: f32, b: f32) -> bool {
            return a != b;
        }
        fn main() {
            let zero: f64 = 0.0;
            let neg_zero: f64 = -0.0;
            let one: f64 = 1.0;
            let two: f64 = 2.0;
            let nan: f64 = zero / zero;
            let inf: f64 = one / zero;
            let neg_inf: f64 = -one / zero;

            println_bool(cmp_f64_ne(nan, nan));
            println_bool(cmp_f64_ne(nan, zero));
            println_bool(cmp_f64_ne(zero, nan));
            println_bool(cmp_f64_ne(neg_zero, zero));
            println_bool(cmp_f64_ne(inf, inf));
            println_bool(cmp_f64_ne(neg_inf, inf));
            println_bool(cmp_f64_ne(one, one));
            println_bool(cmp_f64_ne(one, two));
            println_bool(cmp_f64_eq(nan, nan));

            let f0: f32 = 0.0 as f32;
            let fn0: f32 = -0.0 as f32;
            let f1: f32 = 1.0 as f32;
            let fnan: f32 = f0 / f0;
            let finf: f32 = f1 / f0;
            println_bool(cmp_f32_ne(fnan, fnan));
            println_bool(cmp_f32_ne(fnan, f0));
            println_bool(cmp_f32_ne(fn0, f0));
            println_bool(cmp_f32_ne(finf, finf));
            println_bool(cmp_f32_ne(f1, f0));
        }
    "#;

    let expected_scalar = "\
true
true
true
false
false
true
false
true
false
true
true
false
false
true
";

    for (backend, opt_level) in [
        (Backend::Auto, 0),      // --dev
        (Backend::Cranelift, 0), // --backend=cranelift
        (Backend::Llvm, 0),      // --backend=llvm
        (Backend::Llvm, 3),      // --release
        (Backend::C, 2),         // --backend=c
    ] {
        let (code, stdout) = compile_and_run_with(scalar_src, backend, opt_level, LtoMode::None);
        assert_eq!(code, 0, "unexpected exit code on {:?} -O{}", backend, opt_level);
        assert_eq!(
            stdout, expected_scalar,
            "scalar float != mismatch on {:?} -O{}",
            backend, opt_level
        );
    }

    let simd_src = r#"
        fn main() {
            let z32: f32 = 0.0 as f32;
            let nz32: f32 = -0.0 as f32;
            let o32: f32 = 1.0 as f32;
            let nan32: f32 = z32 / z32;
            let inf32: f32 = o32 / z32;

            // Lane 0: nan != nan -> true (bit 0 = 1)
            // Lane 1: nan != 0.0 -> true (bit 1 = 2)
            // Lane 2: -0.0 != 0.0 -> false (bit 2 = 0)
            // Lane 3: inf != inf -> false (bit 3 = 0)
            let a32 = Simd<f32, 4>::from_array([nan32, nan32, nz32, inf32]);
            let b32 = Simd<f32, 4>::from_array([nan32, z32, z32, inf32]);
            let m32 = simd_ne(a32, b32);
            println_i64(simd_bitmask(m32) as i64);

            // Lane 0: 1.0 != 2.0 -> true (bit 0 = 1)
            // Lane 1: 1.0 != 1.0 -> false (bit 1 = 0)
            // Lane 2: 0.0 != nan -> true (bit 2 = 4)
            // Lane 3: -inf != inf -> true (bit 3 = 8)
            let c32 = Simd<f32, 4>::from_array([1.0 as f32, 1.0 as f32, z32, -inf32]);
            let d32 = Simd<f32, 4>::from_array([2.0 as f32, 1.0 as f32, nan32, inf32]);
            let m32_2 = simd_ne(c32, d32);
            println_i64(simd_bitmask(m32_2) as i64);

            let z64: f64 = 0.0;
            let nan64: f64 = z64 / z64;
            // Lane 0: nan != nan -> true (bit 0 = 1)
            // Lane 1: 0.0 != -0.0 -> false (bit 1 = 0)
            let a64 = Simd<f64, 2>::from_array([nan64, z64]);
            let b64 = Simd<f64, 2>::from_array([nan64, -0.0]);
            let m64 = simd_ne(a64, b64);
            println_i64(simd_bitmask(m64) as i64);
        }
    "#;

    let expected_simd = "3\n13\n1\n";

    for (backend, opt_level) in [
        (Backend::Auto, 0), // --dev
        (Backend::Llvm, 0), // --backend=llvm
        (Backend::Llvm, 3), // --release
        (Backend::C, 2),    // --backend=c
    ] {
        let (code, stdout) = compile_and_run_with(simd_src, backend, opt_level, LtoMode::None);
        assert_eq!(code, 0, "unexpected exit code on {:?} -O{}", backend, opt_level);
        assert_eq!(
            stdout, expected_simd,
            "SIMD float != mismatch on {:?} -O{}",
            backend, opt_level
        );
    }
}

