use std::path::{Path, PathBuf};
use std::process::Command;

use ichor_driver::{
    check_source, compile_file, Backend, CompileOptions, EmitKind, ExecCommandExt,
};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run_fixture_on_backend(rel_path: &str, backend: Backend, tag: &str) -> String {
    let fixture = workspace_root().join(rel_path);
    let bin = std::env::temp_dir().join(format!(
        "ichor_layout_test_{}_{}_{}",
        tag,
        std::process::id(),
        fixture.file_stem().unwrap().to_str().unwrap()
    ));
    let opts = CompileOptions {
        backend,
        opt_level: if backend == Backend::Llvm { 3 } else { 0 },
        emit: EmitKind::Binary,
        output_path: Some(bin.clone()),
        ..Default::default()
    };
    let res = compile_file(&fixture, &opts)
        .unwrap_or_else(|e| panic!("failed to compile {} on {:?}: {:?}", rel_path, backend, e));
    let out_bin = res.output_binary.expect("binary output");
    let output = Command::new(&out_bin)
        .output_retry()
        .expect("execute binary");
    let _ = std::fs::remove_file(&out_bin);
    assert!(
        output.status.success(),
        "{} exited with {:?} on {:?}: stderr={}",
        rel_path,
        output.status.code(),
        backend,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8 stdout")
}

fn emit_fixture(rel_path: &str, emit: EmitKind) -> String {
    let fixture = workspace_root().join(rel_path);
    let opts = CompileOptions {
        emit,
        ..Default::default()
    };
    let res = compile_file(&fixture, &opts)
        .unwrap_or_else(|e| panic!("failed to emit {:?} for {}: {:?}", emit, rel_path, e));
    res.emitted_text.expect("emitted text")
}

#[test]
fn conformance_struct_layout_compaction_all_backends() {
    let expected = "\
16
8
0
8
12
13
24
8
0
8
16
20
13
1
1
9
64
64
3127
";

    for (backend, tag) in [
        (Backend::Llvm, "llvm"),
        (Backend::Cranelift, "clif"),
        (Backend::C, "c"),
        (Backend::Native, "native"),
    ] {
        let out = run_fixture_on_backend(
            "tests/conformance/layout/struct_layout_compaction.ichor",
            backend,
            tag,
        );
        assert_eq!(
            out, expected,
            "layout compaction output mismatch on {:?}",
            backend
        );
    }

    // Verify --emit=layout report
    let layout_dump = emit_fixture(
        "tests/conformance/layout/struct_layout_compaction.ichor",
        EmitKind::Layout,
    );
    assert!(
        layout_dump.contains("struct HotRecord [repr=ichor (ABI-free), layout=AoS, size=16, align=8, padding=2]"),
        "unexpected HotRecord layout dump:\n{}",
        layout_dump
    );
    assert!(
        layout_dump.contains("struct CRecord [repr=C, layout=AoS, size=24, align=8, padding=10]"),
        "unexpected CRecord layout dump:\n{}",
        layout_dump
    );
    assert!(
        layout_dump.contains("struct WireHeader [repr=packed, layout=AoS, size=13, align=1, padding=0]"),
        "unexpected WireHeader layout dump:\n{}",
        layout_dump
    );
    assert!(
        layout_dump.contains("struct CacheLineCounter [repr=ichor (ABI-free), layout=AoS, size=64, align=64, padding=48]"),
        "unexpected CacheLineCounter layout dump:\n{}",
        layout_dump
    );

    // Verify LLVM IR struct definitions match physical layout, packed syntax, and @align(64) padding
    let llvm_ir = emit_fixture(
        "tests/conformance/layout/struct_layout_compaction.ichor",
        EmitKind::LlvmIr,
    );
    assert!(
        llvm_ir.contains("%struct.HotRecord = type { i64, i32, i8, i8 }"),
        "HotRecord LLVM type should be reordered:\n{}",
        llvm_ir
    );
    assert!(
        llvm_ir.contains("%struct.CRecord = type { i8, i64, i8, i32 }"),
        "CRecord LLVM type should preserve C order:\n{}",
        llvm_ir
    );
    assert!(
        llvm_ir.contains("%struct.WireHeader = type <{ i8, i64, i32 }>"),
        "WireHeader LLVM type should be packed:\n{}",
        llvm_ir
    );
    assert!(
        llvm_ir.contains("%struct.CacheLineCounter = type { i64, i64, [48 x i8] }"),
        "CacheLineCounter LLVM type should include tail padding to 64B:\n{}",
        llvm_ir
    );
}

#[test]
fn conformance_soa_particles_layout_and_execution() {
    let expected = "\
64
64
2.500000
4.000000
";
    for (backend, tag) in [
        (Backend::Llvm, "llvm"),
        (Backend::Cranelift, "clif"),
        (Backend::C, "c"),
    ] {
        let out = run_fixture_on_backend(
            "tests/conformance/layout/soa_particles.ichor",
            backend,
            tag,
        );
        assert_eq!(out, expected, "SoA fixture mismatch on {:?}", backend);
    }

    let layout_dump = emit_fixture(
        "tests/conformance/layout/soa_particles.ichor",
        EmitKind::Layout,
    );
    assert!(
        layout_dump.contains("struct Particle [repr=ichor (ABI-free), layout=SoA, size=64, align=64"),
        "unexpected Particle SoA layout dump:\n{}",
        layout_dump
    );
    assert!(
        layout_dump.contains("column px: f64 (elem_size=8, col_align=64"),
        "missing 64B-aligned px column in layout dump:\n{}",
        layout_dump
    );
}

#[test]
fn conformance_zero_alloc_iterator_has_no_heap_allocations() {
    // Sum of 2 * v for v in [3, 4, 5, 6, 7, 8] = 2 * 33 = 66
    let expected = "66\n";
    for (backend, tag) in [
        (Backend::Llvm, "llvm"),
        (Backend::Cranelift, "clif"),
        (Backend::C, "c"),
    ] {
        let out = run_fixture_on_backend(
            "tests/conformance/layout/zero_alloc_iter.ichor",
            backend,
            tag,
        );
        assert_eq!(out, expected, "zero_alloc_iter mismatch on {:?}", backend);
    }

    let llvm_ir = emit_fixture(
        "tests/conformance/layout/zero_alloc_iter.ichor",
        EmitKind::LlvmIr,
    );
    // The declaration of @malloc exists in the module header, but no call to @malloc may appear
    assert!(
        !llvm_ir.contains("call noalias ptr @malloc"),
        "zero_alloc_iter must not perform any heap allocations:\n{}",
        llvm_ir
    );
}

#[test]
fn conformance_llvm_ir_aliasing_attributes() {
    let out = run_fixture_on_backend(
        "tests/conformance/layout/ir_aliasing.ichor",
        Backend::Llvm,
        "llvm",
    );
    // (1+4) + (2+6) + (3+8) + (4+10) = 5 + 8 + 11 + 14 = 38.000000
    assert_eq!(out, "38.000000\n");

    let llvm_ir = emit_fixture(
        "tests/conformance/layout/ir_aliasing.ichor",
        EmitKind::LlvmIr,
    );
    // Exclusive &mut Vec4 => noalias noundef nonnull align 8 dereferenceable(32)
    assert!(
        llvm_ir.contains("define void @ichor_fn_saxpy_vec4(ptr noalias noundef nonnull align 8 dereferenceable(32) %_p0, ptr noundef nonnull readonly align 8 dereferenceable(32) %_p1, double noundef %_p2)"),
        "saxpy_vec4 missing expected LLVM aliasing attributes:\n{}",
        llvm_ir
    );
    // Aggregate sret + owned Box<Vec4> => both have noalias noundef nonnull align 8 dereferenceable(32)
    assert!(
        llvm_ir.contains("define void @ichor_fn_consume_box(ptr noalias noundef nonnull align 8 dereferenceable(32) %_sret, ptr noalias noundef nonnull align 8 dereferenceable(32) %_p0)"),
        "consume_box missing expected LLVM aliasing attributes:\n{}",
        llvm_ir
    );

    // Also verify existing benchmark workload vec_fma.ichor retains strict LLVM alias attributes
    let vec_fma_path = workspace_root().join("benchmarks/workloads/vec_fma.ichor");
    if Path::new(&vec_fma_path).exists() {
        let bench_ir = emit_fixture("benchmarks/workloads/vec_fma.ichor", EmitKind::LlvmIr);
        assert!(bench_ir.contains("noalias"), "vec_fma IR missing noalias");
        assert!(bench_ir.contains("noundef"), "vec_fma IR missing noundef");
        assert!(bench_ir.contains("nonnull"), "vec_fma IR missing nonnull");
        assert!(
            bench_ir.contains("dereferenceable("),
            "vec_fma IR missing dereferenceable"
        );
    }
}

#[test]
fn rejects_soa_combined_with_repr_c() {
    let src = r#"
@layout(SoA)
@repr(C)
struct BadSoA {
    x: f64,
    y: f64,
}
fn main() -> i64 { return 0; }
"#;
    let err = check_source(src).expect_err("must reject @layout(SoA) + @repr(C)");
    assert!(
        err.iter().any(|d| d.code == "E0240"),
        "expected E0240, got: {:?}",
        err
    );
}

#[test]
fn rejects_soa_with_self_referential_or_reference_field() {
    let src_self_ref = r#"
@layout(SoA)
struct SelfRefNode {
    val: i64,
    next: Box<SelfRefNode>,
}
fn main() -> i64 { return 0; }
"#;
    let err1 = check_source(src_self_ref).expect_err("must reject self-referential @layout(SoA)");
    assert!(
        err1.iter().any(|d| d.code == "E0241"),
        "expected E0241 for self-referential SoA, got: {:?}",
        err1
    );

    let src_ref = r#"
@layout(SoA)
struct RefSoA {
    ptr: &i64,
}
fn main() -> i64 { return 0; }
"#;
    let err2 = check_source(src_ref).expect_err("must reject reference field in @layout(SoA)");
    assert!(
        err2.iter().any(|d| d.code == "E0241"),
        "expected E0241 for reference field in SoA, got: {:?}",
        err2
    );
}

#[test]
fn rejects_non_power_of_two_align() {
    let src = r#"
@align(3)
struct BadAlign {
    x: i64,
}
fn main() -> i64 { return 0; }
"#;
    let err = check_source(src).expect_err("must reject @align(3)");
    assert!(
        err.iter().any(|d| d.code == "E0242"),
        "expected E0242 for @align(3), got: {:?}",
        err
    );
}
