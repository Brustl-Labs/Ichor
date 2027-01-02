mod common;

use std::path::Path;
use std::process::Command;

use common::{execute_compiled_binary, temp_path};
use ichor_driver::{
    check_source, compile_file, compile_source, Backend, CompileOptions, EmitKind, ExecCommandExt,
    TargetConfig,
};

fn build_and_run(src: &str, name: &str, opts: CompileOptions) -> (i32, String) {
    let bin = temp_path(name, "");
    let mut full_opts = opts;
    full_opts.output_path = Some(bin.clone());
    compile_source(src, &full_opts).unwrap_or_else(|diags| {
        panic!("compilation failed for `{}`: {:#?}", name, diags);
    });
    let out = execute_compiled_binary(&bin);
    let _ = std::fs::remove_file(&bin);
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    (code, stdout)
}

fn disassemble_fn(bin: &Path, symbol_substr: &str) -> String {
    let objdump = Command::new("objdump")
        .arg("-d")
        .arg(bin)
        .output()
        .expect("run objdump -d");
    assert!(objdump.status.success(), "objdump failed");
    let disasm = String::from_utf8_lossy(&objdump.stdout);
    let mut collecting = false;
    let mut out = String::new();
    for line in disasm.lines() {
        if line.ends_with(">:") {
            collecting = line.contains(symbol_substr);
        }
        if collecting {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

fn disassemble_fn_or_main(bin: &Path, symbol_substr: &str) -> String {
    let asm = disassemble_fn(bin, symbol_substr);
    if asm.is_empty() {
        disassemble_fn(bin, "<main>")
    } else {
        asm
    }
}

fn has_wide_vector_reg(asm: &str) -> bool {
    asm.contains("%ymm") || asm.contains("%zmm")
}

fn has_packed_vector_reg(asm: &str) -> bool {
    has_wide_vector_reg(asm) || asm.contains("%xmm")
}

#[test]
fn test_simd_f32x8_i32x8_u8x32_kernels_and_ops() {
    let src = r#"
fn kernel_f32x8(a: &[f32; 16], b: &[f32; 16], out: &mut [f32; 16]) -> f32 {
    let va = Simd<f32, 8>::load(a, 0);
    let vb = Simd<f32, 8>::load(b, 0);
    let vc = Simd<f32, 8>::splat(2.0);
    let vf = simd_fma(va, vb, vc);
    let sum_v = vf + va - Simd<f32, 8>::splat(1.0);
    simd_store(out, 0, sum_v);

    // Shuffle reverse first 4 and last 4
    let rev = simd_shuffle(va, vb, [7, 6, 5, 4, 3, 2, 1, 0]);
    let lane0 = simd_extract(rev, 0);
    let upd = simd_insert(rev, 0, lane0 + 1.0);
    simd_store(out, 8, upd);

    // Comparisons, select, any/all/bitmask
    let mask = simd_gt(va, Simd<f32, 8>::splat(4.0));
    let selected = simd_select(mask, va, Simd<f32, 8>::splat(0.0));
    let rsum = simd_reduce_add(selected);
    let rmin = simd_reduce_min(va);
    let rmax = simd_reduce_max(va);

    let mut bonus = 0.0 as f32;
    if simd_any(mask) && !simd_all(mask) {
        bonus = simd_bitmask(mask) as f32;
    }
    return rsum + rmin + rmax + bonus;
}

fn kernel_i32x8(a: &[i32; 8], b: &[i32; 8]) -> i32 {
    let va = Simd<i32, 8>::from_array(*a);
    let vb = Simd<i32, 8>::from_array(*b);
    let sum = va + vb;
    let diff = va - vb;
    let prod = sum * Simd<i32, 8>::splat(2);
    let masked = simd_select(simd_ge(va, Simd<i32, 8>::splat(5)), prod, diff);
    let arr = simd_to_array(masked);
    return simd_reduce_add(masked) + arr[0] + simd_reduce_min(va) + simd_reduce_max(vb);
}

fn kernel_u8x32(buf: &[u8; 32], out: &mut [u8; 32]) -> i64 {
    let v = Simd<u8, 32>::load(buf, 0);
    let ones = Simd<u8, 32>::splat(1);
    let inc = v + ones;
    simd_store(out, 0, inc);
    let eq_mask = simd_eq(v, Simd<u8, 32>::splat(7));
    let bits = simd_bitmask(eq_mask);
    let total = simd_reduce_add(inc) as i64;
    return total + (bits as i64);
}

fn kernel_masked_load_store(src: &[f32; 8], dst: &mut [f32; 8]) -> f32 {
    let idx = Simd<i32, 8>::from_array([0, 1, 2, 3, 4, 5, 6, 7]);
    let mask = simd_lt(idx, Simd<i32, 8>::splat(4));
    let loaded = Simd<f32, 8>::load_masked(src, 0, mask, Simd<f32, 8>::splat(10.0));
    simd_store_masked(dst, 0, mask, loaded + Simd<f32, 8>::splat(1.0));
    return simd_reduce_add(loaded);
}

fn main() {
    let a: [f32; 16] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let b: [f32; 16] = [2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let mut out_f = [0.0 as f32; 16];
    let rf = kernel_f32x8(&a, &b, &mut out_f);
    // selected (>4): 5+6+7+8 = 26, rmin = 1, rmax = 8, bitmask = 0b11110000 = 240 => 275
    println_i64(rf as i64);
    // out_f[0] = (1*2 + 2) + 1 - 1 = 4, out_f[8] = 8 + 1 = 9
    println_i64(out_f[0] as i64);
    println_i64(out_f[8] as i64);

    let ia: [i32; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    let ib: [i32; 8] = [10, 10, 10, 10, 10, 10, 10, 10];
    let ri = kernel_i32x8(&ia, &ib);
    // lanes 0..3 (<5): diff = -9,-8,-7,-6 (sum -30); lanes 4..7 (>=5): (ia+ib)*2 = 30,32,34,36 (sum 132)
    // reduce_add = 102, arr[0] = -9, rmin = 1, rmax = 10 => 104
    println_i64(ri as i64);

    let mut ub = [2 as u8; 32];
    ub[0] = 7;
    ub[3] = 7;
    let mut uout = [0 as u8; 32];
    let ru = kernel_u8x32(&ub, &mut uout);
    // inc: 30 lanes of 3 (90) + 2 lanes of 8 (16) = 106; bits = (1<<0)|(1<<3) = 9 => 115
    println_i64(ru);

    let msrc: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 99.0, 99.0, 99.0, 99.0];
    let mut mdst: [f32; 8] = [50.0, 50.0, 50.0, 50.0, 50.0, 50.0, 50.0, 50.0];
    let rm = kernel_masked_load_store(&msrc, &mut mdst);
    // loaded = [1, 2, 3, 4, 10, 10, 10, 10] => sum = 50
    // mdst = [2, 3, 4, 5, 50, 50, 50, 50] => mdst[0]=2, mdst[4]=50
    println_i64(rm as i64);
    println_i64(mdst[0] as i64);
    println_i64(mdst[4] as i64);
}
"#;
    let opts = CompileOptions {
        backend: Backend::Auto,
        opt_level: 3,
        target: TargetConfig {
            target_cpu: Some("native".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let (code, stdout) = build_and_run(src, "kernels_all", opts);
    assert_eq!(code, 0);
    assert_eq!(stdout, "275\n4\n9\n104\n115\n50\n2\n50\n");
}

#[test]
fn test_simd_disassembly_contains_avx2_and_fma_with_target_cpu_native() {
    let src = r#"
fn fma_f32x8(a: &[f32; 8], b: &[f32; 8], c: &[f32; 8], out: &mut [f32; 8]) {
    let va = Simd<f32, 8>::load(a, 0);
    let vb = Simd<f32, 8>::load(b, 0);
    let vc = Simd<f32, 8>::load(c, 0);
    let r = simd_fma(va, vb, vc);
    simd_store(out, 0, r);
}

fn add_i32x8(a: &[i32; 8], b: &[i32; 8], out: &mut [i32; 8]) {
    let va = Simd<i32, 8>::load(a, 0);
    let vb = Simd<i32, 8>::load(b, 0);
    simd_store(out, 0, va + vb);
}

fn add_u8x32(a: &[u8; 32], b: &[u8; 32], out: &mut [u8; 32]) {
    let va = Simd<u8, 32>::load(a, 0);
    let vb = Simd<u8, 32>::load(b, 0);
    simd_store(out, 0, va + vb);
}

fn main() {
    let z = sys_args_count() - 1;
    let mut a = [1.0 as f32; 8];
    let mut b = [2.0 as f32; 8];
    let mut c = [3.0 as f32; 8];
    a[z] = (1.0 as f32) + (z as f32);
    b[z] = (2.0 as f32) + (z as f32);
    c[z] = (3.0 as f32) + (z as f32);
    let mut of = [0.0 as f32; 8];
    fma_f32x8(&a, &b, &c, &mut of);

    let mut ia = [1 as i32; 8];
    let mut ib = [2 as i32; 8];
    ia[z] = (1 as i32) + (z as i32);
    ib[z] = (2 as i32) + (z as i32);
    let mut oi = [0 as i32; 8];
    add_i32x8(&ia, &ib, &mut oi);

    let mut ua = [3 as u8; 32];
    let mut ub = [4 as u8; 32];
    ua[z] = (3 as u8) + (z as u8);
    ub[z] = (4 as u8) + (z as u8);
    let mut ou = [0 as u8; 32];
    add_u8x32(&ua, &ub, &mut ou);

    println_i64((of[z] as i64) + (oi[z] as i64) + (ou[z] as i64));
}
"#;
    // Check LLVM IR lowers directly to native <N x T> vector ops (no scalar fallback loops)
    let ir_res = compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            target: TargetConfig {
                target_cpu: Some("native".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .expect("emit llvm ir");
    let ir = ir_res.emitted_text.unwrap();
    assert!(ir.contains("<8 x float>"), "expected <8 x float> in IR");
    assert!(ir.contains("<8 x i32>"), "expected <8 x i32> in IR");
    assert!(ir.contains("<32 x i8>"), "expected <32 x i8> in IR");
    assert!(
        ir.contains("@llvm.fma.v8f32"),
        "expected @llvm.fma.v8f32 intrinsic in IR"
    );

    // Compile binary with -C target-cpu=native and verify objdump disassembly
    let bin = temp_path("simd_disasm", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            target: TargetConfig {
                target_cpu: Some("native".into()),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .expect("compile native simd binary");

    let fma_asm = disassemble_fn_or_main(&bin, "ichor_fn_fma_f32x8");
    let i32_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_i32x8");
    let u8_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_u8x32");

    assert!(
        has_wide_vector_reg(&fma_asm) && fma_asm.contains("vfmadd"),
        "expected AVX2/AVX-512 (%ymm/%zmm) + vfmadd in fma_f32x8, got:\n{}",
        fma_asm
    );
    assert!(
        has_wide_vector_reg(&i32_asm) && i32_asm.contains("vpaddd"),
        "expected AVX2/AVX-512 (%ymm/%zmm) + vpaddd in add_i32x8, got:\n{}",
        i32_asm
    );
    assert!(
        has_wide_vector_reg(&u8_asm) && u8_asm.contains("vpaddb"),
        "expected AVX2/AVX-512 (%ymm/%zmm) + vpaddb in add_u8x32, got:\n{}",
        u8_asm
    );

    let out = Command::new(&bin).output_retry().expect("run binary");
    let _ = std::fs::remove_file(&bin);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "15\n");
}

#[test]
fn test_scalar_slice_add_and_dot_product_autovectorization() {
    let src = r#"
fn slice_add(a: &[f32; 1024], b: &[f32; 1024], out: &mut [f32; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

#[fast_math]
fn dot_product(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

fn main() {
    let z = sys_args_count() - 1;
    let mut a = [1.5 as f32; 1024];
    let mut b = [2.0 as f32; 1024];
    a[z] = (1.5 as f32) + (z as f32);
    b[z] = (2.0 as f32) + (z as f32);
    let mut out = [0.0 as f32; 1024];
    slice_add(&a, &b, &mut out);
    let d = dot_product(&a, &b);
    println_i64((out[z] as i64) + (d as i64));
}
"#;
    let target = TargetConfig {
        target_cpu: Some("native".into()),
        ..Default::default()
    };

    // 1. Verify LLVM IR carries noalias, noundef, dereferenceable, and getelementptr inbounds
    //    without hardcoded !llvm.loop vectorization metadata
    let ir = compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            target: target.clone(),
            ..Default::default()
        },
    )
    .expect("emit IR")
    .emitted_text
    .unwrap();
    assert!(ir.contains("noalias"), "expected noalias metadata in IR");
    assert!(ir.contains("noundef"), "expected noundef metadata in IR");
    assert!(
        ir.contains("dereferenceable("),
        "expected dereferenceable metadata in IR"
    );
    assert!(
        ir.contains("getelementptr inbounds"),
        "expected getelementptr inbounds in IR"
    );
    assert!(
        !ir.contains("!llvm.loop") && !ir.contains("llvm.loop.vectorize.enable"),
        "expected IR to omit hardcoded !llvm.loop vectorization metadata"
    );

    // 2. Compile and verify objdump confirms packed vectorization on both loops
    let bin = temp_path("autovec", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            target,
            ..Default::default()
        },
    )
    .expect("compile autovec");

    let add_asm = disassemble_fn_or_main(&bin, "ichor_fn_slice_add");
    let dot_asm = disassemble_fn_or_main(&bin, "ichor_fn_dot_product");
    assert!(
        has_packed_vector_reg(&add_asm) && add_asm.contains("vaddps"),
        "expected auto-vectorized packed vaddps in slice_add, got:\n{}",
        add_asm
    );
    assert!(
        has_packed_vector_reg(&dot_asm) && dot_asm.contains("vfmadd"),
        "expected auto-vectorized packed vfmadd in dot_product, got:\n{}",
        dot_asm
    );

    let out = Command::new(&bin).output_retry().expect("run autovec");
    let _ = std::fs::remove_file(&bin);
    assert!(out.status.success());
    // out[0] = 3.5 -> 3; d = 1024 * 3.0 = 3072 => 3075
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3075\n");
}

#[test]
fn test_multiversioning_selective_cloning_and_runtime_dispatch() {
    let src = r#"
fn plain_helper(x: i64) -> i64 {
    return x + 1;
}

#[multiversion(avx2, sse4_2)]
fn mv_fma_kernel(a: &[f32; 16], b: &[f32; 16], out: &mut [f32; 16]) -> f32 {
    let mut acc = Simd<f32, 8>::splat(0.0);
    let mut i = 0;
    while i < 16 {
        let va = Simd<f32, 8>::load(a, i);
        let vb = Simd<f32, 8>::load(b, i);
        let res = simd_fma(va, vb, Simd<f32, 8>::splat(1.0));
        simd_store(out, i, res);
        acc = acc + res;
        i += 8;
    }
    return simd_reduce_add(acc);
}

fn main() {
    let a = [2.0 as f32; 16];
    let b = [3.0 as f32; 16];
    let mut out = [0.0 as f32; 16];
    let total = mv_fma_kernel(&a, &b, &mut out);
    println_bool(cpu_has_avx2());
    println_i64(plain_helper(total as i64));
}
"#;
    // Compile WITHOUT -C target-cpu=native so baseline is pure x86-64 (SSE2) while .avx2 clone uses AVX2+FMA
    let ir = compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            ..Default::default()
        },
    )
    .expect("emit multiversion IR")
    .emitted_text
    .unwrap();

    // Only annotated function is cloned; plain_helper is NOT cloned
    assert!(ir.contains("@ichor_fn_mv_fma_kernel.avx2"));
    assert!(ir.contains("@ichor_fn_mv_fma_kernel.sse4_2"));
    assert!(ir.contains("@ichor_fn_mv_fma_kernel.baseline"));
    assert!(ir.contains("@ichor_mv_ptr_mv_fma_kernel"));
    assert!(ir.contains("@llvm.global_ctors"));
    assert!(
        !ir.contains("@ichor_fn_plain_helper.avx2"),
        "non-annotated function must NOT be cloned"
    );

    let bin = temp_path("multiversion", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            ..Default::default()
        },
    )
    .expect("compile multiversion binary");

    // Verify .avx2 clone uses AVX2+FMA and .baseline clone does NOT use %ymm or vfmadd on x86_64
    #[cfg(target_arch = "x86_64")]
    {
        let avx2_asm = disassemble_fn(&bin, "ichor_fn_mv_fma_kernel.avx2");
        let base_asm = disassemble_fn(&bin, "ichor_fn_mv_fma_kernel.baseline");
        assert!(
            avx2_asm.contains("%ymm") && avx2_asm.contains("vfmadd"),
            "expected AVX2+FMA in .avx2 clone, got:\n{}",
            avx2_asm
        );
        assert!(
            !has_wide_vector_reg(&base_asm) && !base_asm.contains("vfmadd"),
            "baseline clone must NOT contain AVX2/AVX-512/FMA instructions, got:\n{}",
            base_asm
        );
    }

    // 1. Run on host: 16 * (2*3 + 1) = 112, +1 = 113
    let out_host = Command::new(&bin)
        .env_remove("ICHOR_DISABLE_AVX2")
        .env_remove("ICHOR_CPU_FEATURES")
        .output_retry()
        .expect("run multiversion on host");
    assert!(out_host.status.success());
    #[cfg(target_arch = "x86_64")]
    assert_eq!(String::from_utf8_lossy(&out_host.stdout), "true\n113\n");
    #[cfg(not(target_arch = "x86_64"))]
    assert_eq!(String::from_utf8_lossy(&out_host.stdout), "false\n113\n");

    // 2. Run with ICHOR_DISABLE_AVX2=1 (clean fallback to sse4_2/baseline)
    let out_no_avx2 = Command::new(&bin)
        .env("ICHOR_DISABLE_AVX2", "1")
        .env_remove("ICHOR_CPU_FEATURES")
        .output_retry()
        .expect("run multiversion with ICHOR_DISABLE_AVX2=1");
    assert!(out_no_avx2.status.success());
    assert_eq!(String::from_utf8_lossy(&out_no_avx2.stdout), "false\n113\n");

    // 3. Run with ICHOR_CPU_FEATURES=baseline (clean fallback to baseline)
    let out_base = Command::new(&bin)
        .env("ICHOR_CPU_FEATURES", "baseline")
        .env_remove("ICHOR_DISABLE_AVX2")
        .output_retry()
        .expect("run multiversion with ICHOR_CPU_FEATURES=baseline");
    let _ = std::fs::remove_file(&bin);
    assert!(out_base.status.success());
    assert_eq!(String::from_utf8_lossy(&out_base.stdout), "false\n113\n");
}

#[test]
fn test_deterministic_fp_by_default_and_explicit_fast_math_opt_in() {
    let src_default = r#"
fn strict_fp(a: f64, b: f64, c: f64) -> f64 {
    return a * b + c;
}
fn main() {
    println_i64(strict_fp(2.0, 3.0, 4.0) as i64);
}
"#;
    let ir_strict = compile_source(
        src_default,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            ..Default::default()
        },
    )
    .expect("emit strict IR")
    .emitted_text
    .unwrap();
    assert!(
        !ir_strict.contains("reassoc") && !ir_strict.contains("contract"),
        "default FP must be strict IEEE-754 without reassoc/contract"
    );

    // Opt-in via -C fast-math
    let ir_cli_fm = compile_source(
        src_default,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            target: TargetConfig {
                fast_math: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .expect("emit fast-math IR")
    .emitted_text
    .unwrap();
    assert!(
        ir_cli_fm.contains("reassoc contract"),
        "expected reassoc contract when -C fast-math is enabled"
    );

    // Opt-in via #[fast_math] attribute
    let src_attr = r#"
#[fast_math]
fn opted_in(a: f64, b: f64, c: f64) -> f64 {
    return a * b + c;
}
fn main() {
    println_i64(opted_in(2.0, 3.0, 4.0) as i64);
}
"#;
    let ir_attr = compile_source(
        src_attr,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            ..Default::default()
        },
    )
    .expect("emit #[fast_math] IR")
    .emitted_text
    .unwrap();
    assert!(
        ir_attr.contains("reassoc contract"),
        "expected reassoc contract for #[fast_math] function"
    );
}

#[test]
fn test_compile_time_simd_diagnostics() {
    // 1. Non-power-of-two lane count
    let err_lanes = check_source(
        "fn f(x: Simd<f32, 3>) -> Simd<f32, 3> { return x; }\nfn main() {}\n",
    )
    .expect_err("expected error for Simd<f32, 3>");
    assert!(
        err_lanes.iter().any(|d| d.code == "E0231" && d.message.contains("power of two")),
        "expected E0231 power-of-two diagnostic, got: {:#?}",
        err_lanes
    );

    // 2. Unsupported element type (struct)
    let err_elem = check_source(
        "struct Foo { x: i64 }\nfn f(v: Simd<Foo, 4>) {}\nfn main() {}\n",
    )
    .expect_err("expected error for Simd<Foo, 4>");
    assert!(
        err_elem.iter().any(|d| d.code == "E0230" && d.message.contains("unsupported SIMD lane type")),
        "expected E0230 lane type diagnostic, got: {:#?}",
        err_elem
    );

    // 3. Invalid shuffle mask (out-of-range index -> E0233; wrong length -> E0232)
    let err_shuf_oob = check_source(
        r#"
fn main() {
    let a = Simd<f32, 4>::splat(1.0);
    let b = Simd<f32, 4>::splat(2.0);
    let _c = simd_shuffle(a, b, [0, 1, 2, 99]);
}
"#,
    )
    .expect_err("expected error for out-of-range shuffle index");
    assert!(
        err_shuf_oob.iter().any(|d| d.code == "E0233" && d.message.contains("out of bounds")),
        "expected E0233 shuffle OOB diagnostic, got: {:#?}",
        err_shuf_oob
    );

    let err_shuf_len = check_source(
        r#"
fn main() {
    let a = Simd<f32, 4>::splat(1.0);
    let b = Simd<f32, 4>::splat(2.0);
    let _c = simd_shuffle(a, b, [0, 1]);
}
"#,
    )
    .expect_err("expected error for wrong-length shuffle mask");
    assert!(
        err_shuf_len.iter().any(|d| d.code == "E0232"),
        "expected E0232 shuffle mask length diagnostic, got: {:#?}",
        err_shuf_len
    );

    // 4. Constant out-of-bounds vector load
    let err_oob = check_source(
        r#"
fn main() {
    let a = [1.0 as f32; 8];
    let _v = Simd<f32, 8>::load(&a, 4);
}
"#,
    )
    .expect_err("expected error for constant OOB simd_load");
    assert!(
        err_oob
            .iter()
            .any(|d| d.code == "E0233" && d.message.contains("out-of-bounds")),
        "expected E0233 OOB diagnostic, got: {:#?}",
        err_oob
    );
}

#[test]
fn test_runtime_oob_simd_load_traps_safely() {
    let src = r#"
fn oob(a: &[f32; 8], idx: i64) -> f32 {
    let v = Simd<f32, 8>::load(a, idx);
    return simd_reduce_add(v);
}
fn main() {
    let a = [1.0 as f32; 8];
    let mut idx = 1;
    if idx < 0 {
        idx = 0;
    }
    println_i64(oob(&a, idx) as i64);
}
"#;
    let bin = temp_path("oob_trap", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 2,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            ..Default::default()
        },
    )
    .expect("compile runtime oob test");
    let out = Command::new(&bin)
        .output_retry()
        .expect("execute oob binary");
    let _ = std::fs::remove_file(&bin);
    assert!(
        !out.status.success(),
        "expected dynamic OOB simd_load to trap and fail, got success"
    );
}

#[test]
fn test_std_simd_import_and_cli_target_flags() {
    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();
    let src_file = temp_path("std_simd_prog", "ichor");
    let bin_file = temp_path("std_simd_bin", "");
    let src = r#"
import std::simd;

fn main() {
    let a = simd_f32x8_splat(2.0);
    let b = simd_f32x8_splat(3.0);
    let c = simd_f32x8_splat(1.0);
    let f = simd_f32x8_fma(a, b, c);
    let d = simd_f32x8_dot(f, simd_f32x8_splat(1.0));
    let s = simd_i32x8_sum(simd_i32x8_splat(5));
    let cnt = simd_u8x32_count_eq(simd_u8x32_splat(9), 9);
    // f = [7;8], d = 56, s = 40, cnt = 32 => 128
    println_i64((d as i64) + (s as i64) + cnt);
}
"#;
    std::fs::write(&src_file, src).expect("write temp ichor file");

    // Verify compile_file with ICHOR_STD_PATH resolves std::simd
    std::env::set_var("ICHOR_STD_PATH", workspace_root);
    compile_file(
        &src_file,
        &CompileOptions {
            backend: Backend::Auto,
            opt_level: 3,
            output_path: Some(bin_file.clone()),
            target: TargetConfig {
                target_cpu: None,
                target_features: vec![
                    "+sse4_2".into(),
                    "+avx".into(),
                    "+avx2".into(),
                    "+fma".into(),
                    "+bmi1".into(),
                    "+bmi2".into(),
                ],
                fast_math: false,
            },
            ..Default::default()
        },
    )
    .expect("compile std::simd program");

    let out = Command::new(&bin_file)
        .output_retry()
        .expect("run std::simd binary");
    let _ = std::fs::remove_file(&src_file);
    let _ = std::fs::remove_file(&bin_file);
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "128\n");
}

#[test]
fn test_autovectorization_uses_ymm_width_for_f32_i32_u8_loops() {
    let src = r#"
fn add_f32_loop(a: &[f32; 1024], b: &[f32; 1024], out: &mut [f32; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

fn add_i32_loop(a: &[i32; 1024], b: &[i32; 1024], out: &mut [i32; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

fn add_u8_loop(a: &[u8; 1024], b: &[u8; 1024], out: &mut [u8; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

fn main() {
    let z = sys_args_count() - 1;
    let mut af = [1.5 as f32; 1024];
    let mut bf = [2.5 as f32; 1024];
    af[z] = (1.5 as f32) + (z as f32);
    bf[z] = (2.5 as f32) + (z as f32);
    let mut outf = [0.0 as f32; 1024];
    add_f32_loop(&af, &bf, &mut outf);

    let mut ai = [10 as i32; 1024];
    let mut bi = [20 as i32; 1024];
    ai[z] = (10 as i32) + (z as i32);
    bi[z] = (20 as i32) + (z as i32);
    let mut outi = [0 as i32; 1024];
    add_i32_loop(&ai, &bi, &mut outi);

    let mut au = [3 as u8; 1024];
    let mut bu = [4 as u8; 1024];
    au[z] = (3 as u8) + (z as u8);
    bu[z] = (4 as u8) + (z as u8);
    let mut outu = [0 as u8; 1024];
    add_u8_loop(&au, &bu, &mut outu);

    println_i64((outf[512 + z] as i64) + (outi[512 + z] as i64) + (outu[512 + z] as i64));
}
"#;
    let host_has_avx2 = {
        #[cfg(target_arch = "x86_64")]
        {
            std::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    };

    let target = if host_has_avx2 {
        TargetConfig {
            target_cpu: Some("native".into()),
            ..Default::default()
        }
    } else {
        TargetConfig {
            target_cpu: None,
            target_features: vec!["+avx2".into(), "+fma".into()],
            fast_math: false,
        }
    };

    let ir = compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            target: target.clone(),
            ..Default::default()
        },
    )
    .expect("emit IR for f32/i32/u8 loops")
    .emitted_text
    .unwrap();
    assert!(
        !ir.contains("!llvm.loop") && !ir.contains("llvm.loop.vectorize.enable"),
        "expected IR to omit hardcoded !llvm.loop vectorization metadata"
    );

    let bin = temp_path("autovec_ymm_widths", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            target,
            ..Default::default()
        },
    )
    .expect("compile f32/i32/u8 autovec binary");

    let f32_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_f32_loop");
    let i32_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_i32_loop");
    let u8_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_u8_loop");

    assert!(
        has_wide_vector_reg(&f32_asm) && f32_asm.contains("vaddps"),
        "expected 256-bit %ymm or 512-bit %zmm vaddps in add_f32_loop, got:\n{}",
        f32_asm
    );
    assert!(
        has_wide_vector_reg(&i32_asm) && i32_asm.contains("vpaddd"),
        "expected 256-bit %ymm or 512-bit %zmm vpaddd in add_i32_loop, got:\n{}",
        i32_asm
    );
    assert!(
        has_wide_vector_reg(&u8_asm) && u8_asm.contains("vpaddb"),
        "expected 256-bit %ymm or 512-bit %zmm vpaddb in add_u8_loop, got:\n{}",
        u8_asm
    );

    if host_has_avx2 {
        let out = Command::new(&bin)
            .output_retry()
            .expect("run autovec_ymm_widths");
        assert!(out.status.success());
        // 4 + 30 + 7 = 41
        assert_eq!(String::from_utf8_lossy(&out.stdout), "41\n");
    }
    let _ = std::fs::remove_file(&bin);
}

#[test]
fn test_strict_fp_reduction_preserves_scalar_order_while_fast_math_vectorizes() {
    let src = r#"
fn dot_f32_strict(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

#[fast_math]
fn dot_f32_fast(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

fn main() {
    let a = [1.5 as f32; 1024];
    let b = [2.0 as f32; 1024];
    let s = dot_f32_strict(&a, &b);
    let f = dot_f32_fast(&a, &b);
    println_i64((s as i64) + (f as i64));
}
"#;
    let host_has_avx2 = {
        #[cfg(target_arch = "x86_64")]
        {
            std::is_x86_feature_detected!("avx2")
        }
        #[cfg(not(target_arch = "x86_64"))]
        {
            false
        }
    };

    let target = if host_has_avx2 {
        TargetConfig {
            target_cpu: Some("native".into()),
            ..Default::default()
        }
    } else {
        TargetConfig {
            target_cpu: None,
            target_features: vec!["+avx2".into(), "+fma".into()],
            fast_math: false,
        }
    };

    let ir = compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::LlvmIr,
            target: target.clone(),
            ..Default::default()
        },
    )
    .expect("emit IR for strict vs fast_math reduction")
    .emitted_text
    .unwrap();
    assert!(
        !ir.contains("!llvm.loop") && !ir.contains("llvm.loop.vectorize.enable"),
        "expected IR to omit hardcoded !llvm.loop vectorization metadata"
    );
    assert!(
        ir.contains("reassoc contract"),
        "expected #[fast_math] function to emit reassoc contract flags"
    );

    let strict_src = r#"
fn dot_f32_strict(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

fn main() {
    let z = sys_args_count() - 1;
    let mut a = [1.5 as f32; 1024];
    let mut b = [2.0 as f32; 1024];
    a[z] = (1.5 as f32) + (z as f32);
    b[z] = (2.0 as f32) + (z as f32);
    println_i64(dot_f32_strict(&a, &b) as i64);
}
"#;
    let fast_src = r#"
#[fast_math]
fn dot_f32_fast(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

fn main() {
    let z = sys_args_count() - 1;
    let mut a = [1.5 as f32; 1024];
    let mut b = [2.0 as f32; 1024];
    a[z] = (1.5 as f32) + (z as f32);
    b[z] = (2.0 as f32) + (z as f32);
    println_i64(dot_f32_fast(&a, &b) as i64);
}
"#;

    let strict_bin = temp_path("fp_strict_only", "");
    compile_source(
        strict_src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(strict_bin.clone()),
            target: target.clone(),
            ..Default::default()
        },
    )
    .expect("compile strict binary");

    let fast_bin = temp_path("fp_fast_only", "");
    compile_source(
        fast_src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(fast_bin.clone()),
            target: target.clone(),
            ..Default::default()
        },
    )
    .expect("compile fast binary");

    let bin = temp_path("fp_strict_vs_fast", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            target,
            ..Default::default()
        },
    )
    .expect("compile strict vs fast_math binary");

    let strict_asm = disassemble_fn_or_main(&strict_bin, "ichor_fn_dot_f32_strict");
    let fast_asm = disassemble_fn_or_main(&fast_bin, "ichor_fn_dot_f32_fast");
    let _ = std::fs::remove_file(&strict_bin);
    let _ = std::fs::remove_file(&fast_bin);

    // Strict IEEE-754 reduction must preserve scalar evaluation order (no packed FP vector ops)
    assert!(
        strict_asm.contains("vaddss") || strict_asm.contains("addss"),
        "expected scalar IEEE-754 addss/vaddss in dot_f32_strict, got:\n{}",
        strict_asm
    );
    assert!(
        !strict_asm.contains("vaddps")
            && !strict_asm.contains("addps")
            && !strict_asm.contains("vmulps")
            && !strict_asm.contains("mulps")
            && !strict_asm.contains("231ps")
            && !strict_asm.contains("213ps")
            && !strict_asm.contains("132ps"),
        "strict IEEE-754 reduction must not reorder via packed vectorization, got:\n{}",
        strict_asm
    );

    // Opt-in #[fast_math] reduction should vectorize using 256-bit %ymm or 512-bit %zmm registers
    assert!(
        has_wide_vector_reg(&fast_asm)
            && (fast_asm.contains("vfmadd") || fast_asm.contains("vaddps")),
        "expected 256-bit %ymm or 512-bit %zmm vectorization in #[fast_math] dot_f32_fast, got:\n{}",
        fast_asm
    );

    if host_has_avx2 {
        let out = Command::new(&bin)
            .output_retry()
            .expect("run fp_strict_vs_fast");
        assert!(out.status.success());
        // 3072 + 3072 = 6144
        assert_eq!(String::from_utf8_lossy(&out.stdout), "6144\n");
    }
    let _ = std::fs::remove_file(&bin);
}

#[test]
fn test_autovectorization_avx512_zmm_disassembly() {
    let src = r#"
fn add_f32_loop(a: &[f32; 1024], b: &[f32; 1024], out: &mut [f32; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

fn add_i32_loop(a: &[i32; 1024], b: &[i32; 1024], out: &mut [i32; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

fn add_u8_loop(a: &[u8; 1024], b: &[u8; 1024], out: &mut [u8; 1024]) {
    let mut i = 0;
    while i < 1024 {
        out[i] = a[i] + b[i];
        i += 1;
    }
}

fn dot_f32_strict(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

#[fast_math]
fn dot_f32_fast(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

fn main() {
    let z = sys_args_count() - 1;
    let mut af = [1.5 as f32; 1024];
    let mut bf = [2.5 as f32; 1024];
    af[z] = (1.5 as f32) + (z as f32);
    bf[z] = (2.5 as f32) + (z as f32);
    let mut outf = [0.0 as f32; 1024];
    add_f32_loop(&af, &bf, &mut outf);

    let mut ai = [10 as i32; 1024];
    let mut bi = [20 as i32; 1024];
    ai[z] = (10 as i32) + (z as i32);
    bi[z] = (20 as i32) + (z as i32);
    let mut outi = [0 as i32; 1024];
    add_i32_loop(&ai, &bi, &mut outi);

    let mut au = [3 as u8; 1024];
    let mut bu = [4 as u8; 1024];
    au[z] = (3 as u8) + (z as u8);
    bu[z] = (4 as u8) + (z as u8);
    let mut outu = [0 as u8; 1024];
    add_u8_loop(&au, &bu, &mut outu);

    let f = dot_f32_fast(&af, &bf);
    println_i64((outf[z] as i64) + (outi[z] as i64) + (outu[z] as i64) + (f as i64));
}
"#;
    let strict_src = r#"
fn dot_f32_strict(a: &[f32; 1024], b: &[f32; 1024]) -> f32 {
    let mut acc = 0.0 as f32;
    let mut i = 0;
    while i < 1024 {
        acc = acc + a[i] * b[i];
        i += 1;
    }
    return acc;
}

fn main() {
    let z = sys_args_count() - 1;
    let mut af = [1.5 as f32; 1024];
    let mut bf = [2.5 as f32; 1024];
    af[z] = (1.5 as f32) + (z as f32);
    bf[z] = (2.5 as f32) + (z as f32);
    println_i64(dot_f32_strict(&af, &bf) as i64);
}
"#;

    // Cross-target an AVX-512 CPU (znver4 emits 512-bit %zmm by default) and inspect disassembly
    // without executing the binary so this test runs cleanly on both AVX2 and AVX-512 hosts.
    let znver4_target = TargetConfig {
        target_cpu: Some("znver4".into()),
        ..Default::default()
    };
    let bin = temp_path("autovec_avx512_zmm", "");
    compile_source(
        src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(bin.clone()),
            target: znver4_target.clone(),
            ..Default::default()
        },
    )
    .expect("compile avx512 znver4 binary");

    let strict_bin = temp_path("autovec_avx512_strict", "");
    compile_source(
        strict_src,
        &CompileOptions {
            backend: Backend::Llvm,
            opt_level: 3,
            emit: EmitKind::Binary,
            output_path: Some(strict_bin.clone()),
            target: znver4_target,
            ..Default::default()
        },
    )
    .expect("compile avx512 znver4 strict binary");

    let f32_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_f32_loop");
    let i32_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_i32_loop");
    let u8_asm = disassemble_fn_or_main(&bin, "ichor_fn_add_u8_loop");
    let strict_asm = disassemble_fn_or_main(&strict_bin, "ichor_fn_dot_f32_strict");
    let fast_asm = disassemble_fn_or_main(&bin, "ichor_fn_dot_f32_fast");
    let _ = std::fs::remove_file(&bin);
    let _ = std::fs::remove_file(&strict_bin);

    assert!(
        f32_asm.contains("%zmm") && has_wide_vector_reg(&f32_asm) && f32_asm.contains("vaddps"),
        "expected 512-bit %zmm vaddps in add_f32_loop for znver4, got:\n{}",
        f32_asm
    );
    assert!(
        i32_asm.contains("%zmm") && has_wide_vector_reg(&i32_asm) && i32_asm.contains("vpaddd"),
        "expected 512-bit %zmm vpaddd in add_i32_loop for znver4, got:\n{}",
        i32_asm
    );
    assert!(
        u8_asm.contains("%zmm") && has_wide_vector_reg(&u8_asm) && u8_asm.contains("vpaddb"),
        "expected 512-bit %zmm vpaddb in add_u8_loop for znver4, got:\n{}",
        u8_asm
    );
    assert!(
        strict_asm.contains("vaddss") || strict_asm.contains("addss"),
        "expected scalar IEEE-754 addss/vaddss in dot_f32_strict for znver4, got:\n{}",
        strict_asm
    );
    assert!(
        !strict_asm.contains("vaddps")
            && !strict_asm.contains("addps")
            && !strict_asm.contains("vmulps")
            && !strict_asm.contains("mulps")
            && !strict_asm.contains("231ps")
            && !strict_asm.contains("213ps")
            && !strict_asm.contains("132ps"),
        "strict IEEE-754 reduction must not reorder via packed vectorization on znver4, got:\n{}",
        strict_asm
    );
    assert!(
        fast_asm.contains("%zmm")
            && has_wide_vector_reg(&fast_asm)
            && (fast_asm.contains("vfmadd") || fast_asm.contains("vaddps")),
        "expected 512-bit %zmm vectorization in #[fast_math] dot_f32_fast for znver4, got:\n{}",
        fast_asm
    );
}

#[test]
fn test_simd_c_backend_portable_execution() {
    let src = r#"
fn kernel_f32x8(a: &[f32; 16], b: &[f32; 16], out: &mut [f32; 16]) -> f32 {
    let va = Simd<f32, 8>::load(a, 0);
    let vb = Simd<f32, 8>::load(b, 0);
    let vc = Simd<f32, 8>::splat(2.0);
    let vf = simd_fma(va, vb, vc);
    let sum_v = vf + va - Simd<f32, 8>::splat(1.0);
    simd_store(out, 0, sum_v);

    let rev = simd_shuffle(va, vb, [7, 6, 5, 4, 3, 2, 1, 0]);
    let lane0 = simd_extract(rev, 0);
    let upd = simd_insert(rev, 0, lane0 + 1.0);
    simd_store(out, 8, upd);

    let mask = simd_gt(va, Simd<f32, 8>::splat(4.0));
    let selected = simd_select(mask, va, Simd<f32, 8>::splat(0.0));
    let rsum = simd_reduce_add(selected);
    let rmin = simd_reduce_min(va);
    let rmax = simd_reduce_max(va);

    let mut bonus = 0.0 as f32;
    if simd_any(mask) && !simd_all(mask) {
        bonus = simd_bitmask(mask) as f32;
    }
    return rsum + rmin + rmax + bonus;
}

fn kernel_u8x16(buf: &[u8; 16], out: &mut [u8; 16]) -> i64 {
    let v = Simd<u8, 16>::load(buf, 0);
    let inc = v + Simd<u8, 16>::splat(1);
    simd_store(out, 0, inc);
    let bits = simd_bitmask(simd_eq(v, Simd<u8, 16>::splat(7)));
    return (simd_reduce_add(inc) as i64) + (bits as i64);
}

fn main() {
    let a: [f32; 16] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let b: [f32; 16] = [2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let mut out_f = [0.0 as f32; 16];
    let rf = kernel_f32x8(&a, &b, &mut out_f);
    println_i64(rf as i64);
    println_i64(out_f[0] as i64);
    println_i64(out_f[8] as i64);

    let mut ub = [2 as u8; 16];
    ub[0] = 7;
    ub[3] = 7;
    let mut uout = [0 as u8; 16];
    // inc: 14*3 + 2*8 = 58; bits = (1<<0)|(1<<3) = 9 => 67
    println_i64(kernel_u8x16(&ub, &mut uout));
}
"#;
    let (code, stdout) = build_and_run(
        src,
        "simd_c_portable",
        CompileOptions {
            backend: Backend::C,
            opt_level: 2,
            ..Default::default()
        },
    );
    assert_eq!(code, 0);
    assert_eq!(stdout, "275\n4\n9\n67\n");
}

#[test]
fn test_simd_dynamic_slice_heap_load_store_both_backends() {
    let src = r#"
import std::alloc::allocator;

fn main() {
    let mut alloc = allocator_system();
    let lay = layout_array_u8(24);
    let res = alloc_allocate_zeroed(&mut alloc, lay);
    if res.err != 0 {
        panic();
    }
    let mut i = 0;
    while i < 24 {
        // SAFETY: `res.ptr` is a 24-byte allocation and `0 <= i < 24`.
        unsafe { buf_write_u8(res.ptr, i, i + 1); }
        i = i + 1;
    }
    // Unaligned offset 3 into a 24-byte heap-backed dynamic slice
    // SAFETY: `res.ptr` points to 24 initialized bytes.
    let s = unsafe { buf_as_slice_u8(res.ptr, 24) };
    let v = Simd<u8, 16>::load(s, 3);
    let doubled = v + v;
    // SAFETY: `s` is no longer used; creates exclusive mutable slice over `res.ptr[0..24]`.
    let sm = unsafe { buf_as_slice_u8_mut(res.ptr, 24) };
    simd_store(sm, 3, doubled);

    // Byte 3 was 4 -> now 8; byte 18 was 19 -> now 38; byte 2 unchanged (3)
    // SAFETY: Reads bytes within the initialized 24-byte allocation `res.ptr`.
    println_i64(unsafe { buf_read_u8(res.ptr, 2) });
    // SAFETY: Index 3 is within the 24-byte allocation `res.ptr`.
    println_i64(unsafe { buf_read_u8(res.ptr, 3) });
    // SAFETY: Index 18 is within the 24-byte allocation `res.ptr`.
    println_i64(unsafe { buf_read_u8(res.ptr, 18) });
    // SAFETY: Index 19 is within the 24-byte allocation `res.ptr`.
    println_i64(unsafe { buf_read_u8(res.ptr, 19) });
    // SAFETY: `res.ptr` was allocated with `layout_array_u8(24)` and is not used afterwards.
    unsafe { alloc_deallocate(&mut alloc, res.ptr, layout_array_u8(24)); }
}
"#;
    let src_file = temp_path("simd_dyn_slice", "ichor");
    std::fs::write(&src_file, src).expect("write temp ichor file");
    for (label, backend) in [("c", Backend::C), ("llvm", Backend::Llvm)] {
        let bin = temp_path(&format!("simd_dyn_slice_{}", label), "");
        compile_file(
            &src_file,
            &CompileOptions {
                backend,
                opt_level: 2,
                output_path: Some(bin.clone()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|diags| {
            panic!("dynamic slice SIMD compile failed on {}: {:#?}", label, diags)
        });
        let out = Command::new(&bin)
            .output_retry()
            .expect("execute dynamic slice SIMD binary");
        let _ = std::fs::remove_file(&bin);
        assert!(
            out.status.success(),
            "dynamic slice SIMD failed on backend {}: {:?}",
            label,
            out.status
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            stdout, "3\n8\n38\n20\n",
            "unexpected dynamic slice SIMD output on backend {}",
            label
        );
    }
    let _ = std::fs::remove_file(&src_file);
}

#[test]
fn test_simd_dynamic_slice_oob_traps_both_backends() {
    let src = r#"
import std::alloc::allocator;

fn trigger_oob(ptr: u64, len: i64, off: i64) -> i64 {
    // SAFETY: Caller passes a valid `len`-byte buffer; `Simd::load` checks `off + 16 <= len`.
    let s = unsafe { buf_as_slice_u8(ptr, len) };
    let v = Simd<u8, 16>::load(s, off);
    return simd_reduce_add(v) as i64;
}

fn main() {
    let mut alloc = allocator_system();
    let lay = layout_array_u8(20);
    let res = alloc_allocate_zeroed(&mut alloc, lay);
    // off=5 + 16 = 21 > 20 => must trap!
    let x = trigger_oob(res.ptr, 20, 5);
    println_i64(x);
    // SAFETY: `res.ptr` was allocated with `layout_array_u8(20)` above.
    unsafe { alloc_deallocate(&mut alloc, res.ptr, layout_array_u8(20)); }
}
"#;
    let src_file = temp_path("simd_dyn_oob", "ichor");
    std::fs::write(&src_file, src).expect("write temp OOB ichor file");
    for (label, backend) in [("c", Backend::C), ("llvm", Backend::Llvm)] {
        let bin = temp_path(&format!("simd_dyn_oob_{}", label), "");
        compile_file(
            &src_file,
            &CompileOptions {
                backend,
                opt_level: 1,
                output_path: Some(bin.clone()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|diags| panic!("compile OOB test on {} failed: {:#?}", label, diags));
        let out = Command::new(&bin)
            .output_retry()
            .expect("execute OOB binary");
        let _ = std::fs::remove_file(&bin);
        assert!(
            !out.status.success(),
            "expected dynamic slice SIMD OOB load to trap on backend {}, but exited with {:?}",
            label,
            out.status
        );
    }
    let _ = std::fs::remove_file(&src_file);
}

#[test]
fn test_simd_async_splat_reduce_and_live_across_await_both_backends() {
    let src = r#"
async fn async_splat_reduce(x: f64) -> f64 {
    let v = Simd<f64, 4>::splat(x);
    yield_now().await;
    let w = v + Simd<f64, 4>::splat(1.5);
    yield_now().await;
    return simd_reduce_add(w);
}

fn main() {
    let res = block_on(async_splat_reduce(2.5));
    // (2.5 + 1.5) * 4 = 16.0
    println_i64(res as i64);
}
"#;
    for (label, backend) in [("llvm", Backend::Llvm), ("c", Backend::C)] {
        let (code, stdout) = build_and_run(
            src,
            &format!("async_simd_splat_reduce_{}", label),
            CompileOptions {
                backend,
                opt_level: 2,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "async SIMD splat/reduce failed on backend {}", label);
        assert_eq!(
            stdout, "16\n",
            "unexpected async SIMD splat/reduce output on backend {}",
            label
        );
    }
}

#[test]
fn test_simd_async_load_store_masked_and_ops_across_await_both_backends() {
    let src = r#"
async fn async_simd_pipeline(scale: f32) -> i64 {
    let src: [f32; 8] = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
    let mut dst: [f32; 8] = [0.0; 8];
    let mut masked_dst: [f32; 8] = [50.0; 8];

    let va = Simd<f32, 8>::load(&src, 0);
    let vb = Simd<f32, 8>::splat(scale);
    let vc = Simd<f32, 8>::splat(1.0);
    let fma_v = simd_fma(va, vb, vc);

    // Keep SIMD values live across suspension point
    yield_now().await;

    simd_store(&mut dst, 0, fma_v);
    let reloaded = Simd<f32, 8>::load(&dst, 0);

    // Masked load and masked store with mask & vector live across await
    let idx = Simd<i32, 8>::from_array([0, 1, 2, 3, 4, 5, 6, 7]);
    let mask = simd_lt(idx, Simd<i32, 8>::splat(4));
    let mloaded = Simd<f32, 8>::load_masked(&src, 0, mask, Simd<f32, 8>::splat(10.0));

    yield_now().await;

    simd_store_masked(&mut masked_dst, 0, mask, mloaded + Simd<f32, 8>::splat(1.0));

    let rev = simd_shuffle(va, reloaded, [7, 6, 5, 4, 3, 2, 1, 0]);
    let lane0 = simd_extract(rev, 0);
    let upd = simd_insert(rev, 0, lane0 + 2.0);
    let selected = simd_select(mask, mloaded, Simd<f32, 8>::splat(0.0));
    let arr = simd_to_array(upd);

    let mut bonus = 0 as i64;
    if simd_any(mask) && !simd_all(mask) {
        bonus = simd_bitmask(mask) as i64;
    }

    // reloaded = [3, 5, 7, 9, 11, 13, 15, 17] => sum = 80
    // selected = [1, 2, 3, 4, 0, 0, 0, 0] => sum = 10
    // arr[0] = 8 + 2 = 10
    // masked_dst[0] = 2, masked_dst[4] = 50
    // bonus = 0b00001111 = 15
    // total = 80 + 10 + 10 + 2 + 50 + 15 = 167
    return (simd_reduce_add(reloaded) as i64)
        + (simd_reduce_add(selected) as i64)
        + (arr[0] as i64)
        + (masked_dst[0] as i64)
        + (masked_dst[4] as i64)
        + bonus;
}

fn main() {
    let total = block_on(async_simd_pipeline(2.0));
    println_i64(total);
}
"#;
    for (label, backend) in [("llvm", Backend::Llvm), ("c", Backend::C)] {
        let (code, stdout) = build_and_run(
            src,
            &format!("async_simd_pipeline_{}", label),
            CompileOptions {
                backend,
                opt_level: 2,
                ..Default::default()
            },
        );
        assert_eq!(code, 0, "async SIMD pipeline failed on backend {}", label);
        assert_eq!(
            stdout, "167\n",
            "unexpected async SIMD pipeline output on backend {}",
            label
        );
    }
}


