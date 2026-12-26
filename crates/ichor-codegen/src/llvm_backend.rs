use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

use crate::{parse_target_feature, LtoMode, PgoMode, TargetConfig};

const TARGET_DATALAYOUT: &str =
    "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128";
const TARGET_TRIPLE: &str = "x86_64-pc-linux-gnu";

/// Returns true if a type is passed/returned via pointer/sret in the uniform Ichor ABI.
/// Including `Type::Simd` guarantees identical SysV ABI across multiversioned ISA clones
/// (e.g., baseline SSE2 vs AVX2), while SROA promotes all local vectors to YMM/XMM registers.
pub(crate) fn is_aggregate(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Struct(_) | Type::Enum(_) | Type::Array { .. } | Type::Simd { .. }
    )
}

pub fn generate_llvm_ir(mir: &MirProgram) -> String {
    generate_llvm_ir_with_options(mir, &TargetConfig::default(), false)
}

pub fn generate_llvm_ir_with_target(mir: &MirProgram, target: &TargetConfig) -> String {
    generate_llvm_ir_with_options(mir, target, false)
}

/// Emits valid textual LLVM 18 IR (opaque pointers) with `noalias`, `noundef`,
/// `dereferenceable`, `inbounds`, native vector IR for `Simd<T, N>`, loop vectorization
/// metadata, optional runtime multiversioning with startup CPUID dispatch, and optional
/// debug overflow-checked arithmetic traps.
pub fn generate_llvm_ir_with_options(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
) -> String {
    let mut out = String::with_capacity(24576);
    let mut fn_buf = String::with_capacity(16384);
    let mut intrinsics: BTreeSet<String> = BTreeSet::new();

    let has_multiversion = mir.functions.iter().any(|f| f.multiversion.is_some());
    let has_cpu_feature_query = mir.functions.iter().any(|f| {
        f.blocks.iter().any(|bb| {
            bb.stmts.iter().any(|s| {
                matches!(
                    s,
                    MirStmt::Assign(_, Rvalue::SimdOp(SimdOp::CpuFeature(_)))
                )
            })
        })
    });
    let need_cpu_init = has_multiversion || has_cpu_feature_query;

    let _ = writeln!(out, "; ModuleID = 'ichor_module'");
    let _ = writeln!(out, "target datalayout = \"{}\"", TARGET_DATALAYOUT);
    let _ = writeln!(out, "target triple = \"{}\"\n", TARGET_TRIPLE);

    // Struct type definitions (emitted in physical layout order from `mir.layouts`)
    for s in &mir.structs {
        let sl = mir.layouts.get(&s.name);
        let is_packed = sl
            .map(|l| l.repr == ichor_ast::ReprKind::Packed)
            .unwrap_or(false);
        let (open_brace, close_brace) = if is_packed { ("<{ ", " }>") } else { ("{ ", " }") };
        let _ = write!(out, "%struct.{} = type {}", s.name, open_brace);
        if let Some(layout) = sl {
            if layout.fields.is_empty() {
                if layout.size > 1 {
                    let _ = write!(out, "[{} x i8]", layout.size);
                } else {
                    out.push_str("i8");
                }
            } else {
                for (i, fl) in layout.fields.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&llvm_type(&fl.ty));
                }
                // If `@align(N)` rounds total size beyond the natural struct size,
                // append explicit tail padding so LLVM struct size and array stride match `layout.size`.
                let last_end = layout
                    .fields
                    .last()
                    .map(|f| f.offset + f.size)
                    .unwrap_or(0);
                let natural_align = if is_packed {
                    1
                } else {
                    layout.fields.iter().map(|f| f.align).max().unwrap_or(1)
                };
                let natural_size = ((last_end + natural_align - 1) & !(natural_align - 1)).max(1);
                if layout.size > natural_size {
                    let pad = layout.size - last_end;
                    let _ = write!(out, ", [{} x i8]", pad);
                }
            }
        } else if s.fields.is_empty() {
            out.push_str("i8");
        } else {
            for (i, (_, fty)) in s.fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(&llvm_type(fty));
            }
        }
        out.push_str(close_brace);
        out.push('\n');
    }
    if !mir.structs.is_empty() {
        out.push('\n');
    }

    // External libc and base LLVM intrinsic declarations
    out.push_str("declare i32 @printf(ptr noundef, ...)\n");
    out.push_str("declare i64 @write(i32 noundef, ptr noundef, i64 noundef)\n");
    out.push_str("declare void @exit(i32 noundef) noreturn\n");
    out.push_str("declare noalias ptr @malloc(i64 noundef)\n");
    out.push_str("declare void @free(ptr noundef)\n");
    out.push_str("declare ptr @getenv(ptr noundef)\n");
    out.push_str("declare void @llvm.memcpy.p0.p0.i64(ptr noalias nocapture writeonly, ptr noalias nocapture readonly, i64, i1 immarg)\n");
    out.push_str("declare void @llvm.trap()\n\n");

    // Constant format strings for built-in print intrinsics
    out.push_str("@.fmt_i64 = private unnamed_addr constant [5 x i8] c\"%lld\\00\", align 1\n");
    out.push_str("@.fmt_i64_ln = private unnamed_addr constant [6 x i8] c\"%lld\\0A\\00\", align 1\n");
    out.push_str("@.fmt_f64 = private unnamed_addr constant [5 x i8] c\"%.6f\\00\", align 1\n");
    out.push_str("@.fmt_f64_ln = private unnamed_addr constant [6 x i8] c\"%.6f\\0A\\00\", align 1\n");
    out.push_str("@.fmt_str = private unnamed_addr constant [3 x i8] c\"%s\\00\", align 1\n");
    out.push_str("@.fmt_str_ln = private unnamed_addr constant [4 x i8] c\"%s\\0A\\00\", align 1\n");
    out.push_str("@.str_true = private unnamed_addr constant [5 x i8] c\"true\\00\", align 1\n");
    out.push_str("@.str_false = private unnamed_addr constant [6 x i8] c\"false\\00\", align 1\n");
    out.push_str("@.msg_assert = private unnamed_addr constant [17 x i8] c\"assertion failed\\0A\", align 1\n");
    out.push_str("@.msg_assert_eq = private unnamed_addr constant [32 x i8] c\"assertion failed: left != right\\0A\", align 1\n");
    out.push_str("@.msg_panic = private unnamed_addr constant [15 x i8] c\"explicit panic\\0A\", align 1\n");
    if need_cpu_init {
        out.push_str(
            "@.env_disable_avx2 = private unnamed_addr constant [19 x i8] c\"ICHOR_DISABLE_AVX2\\00\", align 1\n",
        );
        out.push_str(
            "@.env_cpu_features = private unnamed_addr constant [19 x i8] c\"ICHOR_CPU_FEATURES\\00\", align 1\n",
        );
        out.push_str("@ichor_cpu_features = internal global i32 0, align 4\n");
        for func in &mir.functions {
            if func.multiversion.is_some() {
                let _ = writeln!(
                    out,
                    "@ichor_mv_ptr_{} = internal global ptr @ichor_fn_{}.baseline, align 8",
                    func.name, func.name
                );
            }
        }
        out.push_str(
            "@llvm.global_ctors = appending global [1 x { i32, ptr, ptr }] [{ i32, ptr, ptr } { i32 65535, ptr @ichor_init_cpu_features, ptr null }]\n",
        );
    }
    out.push('\n');

    // Built-in print helper definitions
    emit_print_helpers(&mut fn_buf);

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let fn_sigs: HashMap<String, (&[LocalId], &Type, Vec<Type>)> = mir
        .functions
        .iter()
        .map(|f| {
            let ptypes = f.params.iter().map(|&pid| f.locals[pid].ty.clone()).collect();
            (f.name.clone(), (f.params.as_slice(), &f.return_type, ptypes))
        })
        .collect();

    // Attribute groups:
    // #0 = default function attributes (with optional static target-cpu/target-features)
    // #1 = baseline x86-64 (+sse2,-sse4.2,-avx,-avx2,-fma)
    // #2 = sse4_2 (+sse4.2,-avx,-avx2,-fma)
    // #3 = avx2 (+avx2,+fma,+bmi,+bmi2)
    let mut mv_functions: Vec<&MirFunction> = Vec::new();

    for func in &mir.functions {
        if let Some(targets) = &func.multiversion {
            mv_functions.push(func);
            let want_avx2 = targets.iter().any(|t| matches!(t.as_str(), "avx2" | "fma" | "avx"));
            let want_sse42 = targets.iter().any(|t| t == "sse4_2");

            // Always emit baseline clone (#1)
            {
                let mut emitter = FnEmitter {
                    out: &mut fn_buf,
                    mir,
                    func,
                    structs: &struct_map,
                    fn_sigs: &fn_sigs,
                    intrinsics: &mut intrinsics,
                    target,
                    overflow_checks,
                    next_reg: 0,
                };
                emitter.emit_function_named(&format!("ichor_fn_{}.baseline", func.name), "#1", true);
            }
            if want_sse42 {
                let mut emitter = FnEmitter {
                    out: &mut fn_buf,
                    mir,
                    func,
                    structs: &struct_map,
                    fn_sigs: &fn_sigs,
                    intrinsics: &mut intrinsics,
                    target,
                    overflow_checks,
                    next_reg: 0,
                };
                emitter.emit_function_named(&format!("ichor_fn_{}.sse4_2", func.name), "#2", true);
            }
            if want_avx2 {
                let mut emitter = FnEmitter {
                    out: &mut fn_buf,
                    mir,
                    func,
                    structs: &struct_map,
                    fn_sigs: &fn_sigs,
                    intrinsics: &mut intrinsics,
                    target,
                    overflow_checks,
                    next_reg: 0,
                };
                emitter.emit_function_named(&format!("ichor_fn_{}.avx2", func.name), "#3", true);
            }

            // Emit runtime dispatch wrapper @ichor_fn_<name>
            emit_multiversion_dispatcher(&mut fn_buf, mir, func);
        } else {
            let mut emitter = FnEmitter {
                out: &mut fn_buf,
                mir,
                func,
                structs: &struct_map,
                fn_sigs: &fn_sigs,
                intrinsics: &mut intrinsics,
                target,
                overflow_checks,
                next_reg: 0,
            };
            emitter.emit_function_named(&format!("ichor_fn_{}", func.name), "#0", false);
        }
    }

    if need_cpu_init {
        emit_cpu_init_ctor(&mut fn_buf, &mv_functions);
    }

    // Emit C main entry point calling @ichor_fn_main
    if let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") {
        fn_buf.push_str("define i32 @main() #0 {\nentry:\n");
        match &main_fn.return_type {
            Type::Unit => {
                fn_buf.push_str("  call void @ichor_fn_main()\n");
                fn_buf.push_str("  ret i32 0\n");
            }
            Type::I32 | Type::U32 => {
                fn_buf.push_str("  %r = call i32 @ichor_fn_main()\n");
                fn_buf.push_str("  ret i32 %r\n");
            }
            Type::I64 | Type::U64 => {
                fn_buf.push_str("  %r = call i64 @ichor_fn_main()\n");
                fn_buf.push_str("  %r32 = trunc i64 %r to i32\n");
                fn_buf.push_str("  ret i32 %r32\n");
            }
            Type::I8 | Type::U8 | Type::Bool => {
                fn_buf.push_str("  %r = call i8 @ichor_fn_main()\n");
                fn_buf.push_str("  %r32 = zext i8 %r to i32\n");
                fn_buf.push_str("  ret i32 %r32\n");
            }
            Type::I16 | Type::U16 => {
                fn_buf.push_str("  %r = call i16 @ichor_fn_main()\n");
                fn_buf.push_str("  %r32 = zext i16 %r to i32\n");
                fn_buf.push_str("  ret i32 %r32\n");
            }
            _ => {
                fn_buf.push_str("  call void @ichor_fn_main()\n");
                fn_buf.push_str("  ret i32 0\n");
            }
        }
        fn_buf.push_str("}\n\n");
    }

    // Insert dynamically required LLVM vector/math intrinsic declarations
    for decl in &intrinsics {
        out.push_str(decl);
        out.push('\n');
    }
    if !intrinsics.is_empty() {
        out.push('\n');
    }
    out.push_str(&fn_buf);

    // Emit attribute groups
    let default_attrs = build_default_fn_attrs(target);
    let _ = writeln!(out, "attributes #0 = {{ {} }}", default_attrs);
    if has_multiversion {
        out.push_str(
            "attributes #1 = { nounwind noinline \"target-cpu\"=\"x86-64\" \"target-features\"=\"+sse2,-sse4.2,-avx,-avx2,-fma\" }\n",
        );
        out.push_str(
            "attributes #2 = { nounwind noinline \"target-cpu\"=\"x86-64\" \"target-features\"=\"+sse4.2,-avx,-avx2,-fma\" }\n",
        );
        out.push_str(
            "attributes #3 = { nounwind noinline \"target-cpu\"=\"x86-64\" \"target-features\"=\"+avx2,+fma,+bmi,+bmi2\" }\n",
        );
    }
    out.push('\n');

    // Explicit LLVM loop vectorization metadata referenced by loop back-edges
    out.push_str("!0 = distinct !{!0, !1, !2, !3}\n");
    out.push_str("!1 = !{!\"llvm.loop.vectorize.enable\", i1 true}\n");
    out.push_str("!2 = !{!\"llvm.loop.interleave.count\", i32 4}\n");
    out.push_str("!3 = !{!\"llvm.loop.vectorize.width\", i32 4}\n");

    out
}

fn build_default_fn_attrs(target: &TargetConfig) -> String {
    let mut parts = vec!["nounwind".to_string()];
    if let Some(cpu) = &target.target_cpu {
        if cpu != "native" {
            parts.push(format!("\"target-cpu\"=\"{}\"", cpu));
        }
    }
    if !target.target_features.is_empty() {
        let mut feats = Vec::new();
        for raw in &target.target_features {
            if let Ok((enabled, llvm_name, _)) = parse_target_feature(raw) {
                let sign = if enabled { '+' } else { '-' };
                feats.push(format!("{}{}", sign, llvm_name));
            }
        }
        if !feats.is_empty() {
            parts.push(format!("\"target-features\"=\"{}\"", feats.join(",")));
        }
    }
    parts.join(" ")
}

fn emit_multiversion_dispatcher(out: &mut String, mir: &MirProgram, func: &MirFunction) {
    let ret_is_agg = is_aggregate(&func.return_type);
    let ret_str = if func.return_type == Type::Unit || ret_is_agg {
        "void".to_string()
    } else {
        format!("noundef {}", llvm_type(&func.return_type))
    };

    let mut param_decls = Vec::new();
    let mut call_args = Vec::new();
    if ret_is_agg {
        let l = layout_of(&func.return_type, &mir.layouts);
        param_decls.push(format!(
            "ptr noalias noundef nonnull align {} dereferenceable({}) %_sret",
            l.align,
            l.size.max(1)
        ));
        call_args.push(format!("ptr noundef nonnull align {} %_sret", l.align));
    }

    for &pid in &func.params {
        let decl = &func.locals[pid];
        let pty_str = if is_aggregate(&decl.ty) {
            let l = layout_of(&decl.ty, &mir.layouts);
            call_args.push(format!("ptr noundef nonnull align {} %_p{}", l.align, decl.id));
            format!(
                "ptr noundef nonnull readonly align {} dereferenceable({}) %_p{}",
                l.align,
                l.size.max(1),
                decl.id
            )
        } else {
            let ll = llvm_type(&decl.ty);
            call_args.push(format!("{} noundef %_p{}", ll, decl.id));
            format!("{} noundef %_p{}", ll, decl.id)
        };
        param_decls.push(pty_str);
    }

    let _ = writeln!(
        out,
        "define {} @ichor_fn_{}({}) #1 {{\nentry:",
        ret_str,
        func.name,
        param_decls.join(", ")
    );
    let _ = writeln!(
        out,
        "  %fp = load ptr, ptr @ichor_mv_ptr_{}, align 8",
        func.name
    );
    if func.return_type == Type::Unit || ret_is_agg {
        let _ = writeln!(out, "  call void %fp({})", call_args.join(", "));
        out.push_str("  ret void\n");
    } else {
        let ll_ret = llvm_type(&func.return_type);
        let _ = writeln!(out, "  %rv = call {} %fp({})", ll_ret, call_args.join(", "));
        let _ = writeln!(out, "  ret {} %rv", ll_ret);
    }
    out.push_str("}\n\n");
}

fn emit_cpu_init_ctor(out: &mut String, mv_functions: &[&MirFunction]) {
    // Bitmask layout in @ichor_cpu_features:
    // bit 0 (1):  sse4_2
    // bit 1 (2):  avx
    // bit 2 (4):  fma
    // bit 3 (8):  avx2
    // bit 4 (16): bmi1
    // bit 5 (32): bmi2
    out.push_str(
        "define internal void @ichor_init_cpu_features() nounwind {\n\
entry:\n\
  ; Query CPUID leaf 1 (SSE4.2, OSXSAVE, AVX, FMA)\n\
  %leaf1 = call { i32, i32, i32, i32 } asm \"cpuid\", \"={ax},={bx},={cx},={dx},{ax},{cx}\"(i32 1, i32 0)\n\
  %ecx1 = extractvalue { i32, i32, i32, i32 } %leaf1, 2\n\
  %has_sse42_b = and i32 %ecx1, 1048576\n\
  %has_sse42 = icmp ne i32 %has_sse42_b, 0\n\
  %m0 = zext i1 %has_sse42 to i32\n\
  %osxsave_b = and i32 %ecx1, 134217728\n\
  %avx_b = and i32 %ecx1, 268435456\n\
  %has_osx = icmp ne i32 %osxsave_b, 0\n\
  %has_avx_bit = icmp ne i32 %avx_b, 0\n\
  %can_xgetbv = and i1 %has_osx, %has_avx_bit\n\
  br i1 %can_xgetbv, label %check_xgetbv, label %after_avx\n\
\n\
check_xgetbv:\n\
  %xcr = call { i32, i32 } asm \"xgetbv\", \"={ax},={dx},{cx}\"(i32 0)\n\
  %xcr0 = extractvalue { i32, i32 } %xcr, 0\n\
  %ymm_bits = and i32 %xcr0, 6\n\
  %os_avx = icmp eq i32 %ymm_bits, 6\n\
  br i1 %os_avx, label %check_leaf7, label %after_avx\n\
\n\
check_leaf7:\n\
  %m1 = or i32 %m0, 2\n\
  %fma_b = and i32 %ecx1, 4096\n\
  %has_fma = icmp ne i32 %fma_b, 0\n\
  %fma_flag = select i1 %has_fma, i32 4, i32 0\n\
  %m2 = or i32 %m1, %fma_flag\n\
  %leaf7 = call { i32, i32, i32, i32 } asm \"cpuid\", \"={ax},={bx},={cx},={dx},{ax},{cx}\"(i32 7, i32 0)\n\
  %ebx7 = extractvalue { i32, i32, i32, i32 } %leaf7, 1\n\
  %avx2_b = and i32 %ebx7, 32\n\
  %has_avx2 = icmp ne i32 %avx2_b, 0\n\
  %avx2_flag = select i1 %has_avx2, i32 8, i32 0\n\
  %bmi1_b = and i32 %ebx7, 8\n\
  %has_bmi1 = icmp ne i32 %bmi1_b, 0\n\
  %bmi1_flag = select i1 %has_bmi1, i32 16, i32 0\n\
  %bmi2_b = and i32 %ebx7, 256\n\
  %has_bmi2 = icmp ne i32 %bmi2_b, 0\n\
  %bmi2_flag = select i1 %has_bmi2, i32 32, i32 0\n\
  %m3 = or i32 %m2, %avx2_flag\n\
  %m4 = or i32 %m3, %bmi1_flag\n\
  %m5 = or i32 %m4, %bmi2_flag\n\
  br label %after_avx\n\
\n\
after_avx:\n\
  %mask_hw = phi i32 [ %m0, %entry ], [ %m0, %check_xgetbv ], [ %m5, %check_leaf7 ]\n\
  ; Check ICHOR_DISABLE_AVX2 env override for deterministic fallback testing\n\
  %env_dis = call ptr @getenv(ptr noundef @.env_disable_avx2)\n\
  %dis_nonnull = icmp ne ptr %env_dis, null\n\
  br i1 %dis_nonnull, label %check_dis_val, label %check_env_feat\n\
\n\
check_dis_val:\n\
  %dis_c0 = load i8, ptr %env_dis, align 1\n\
  %dis_is_set = icmp ne i8 %dis_c0, 48\n\
  %dis_not_empty = icmp ne i8 %dis_c0, 0\n\
  %do_disable = and i1 %dis_is_set, %dis_not_empty\n\
  %masked_no_avx2 = and i32 %mask_hw, -13\n\
  %mask_after_dis = select i1 %do_disable, i32 %masked_no_avx2, i32 %mask_hw\n\
  br label %check_env_feat\n\
\n\
check_env_feat:\n\
  %mask_pre_feat = phi i32 [ %mask_hw, %after_avx ], [ %mask_after_dis, %check_dis_val ]\n\
  %env_feat = call ptr @getenv(ptr noundef @.env_cpu_features)\n\
  %feat_nonnull = icmp ne ptr %env_feat, null\n\
  br i1 %feat_nonnull, label %parse_env_feat, label %store_features\n\
\n\
parse_env_feat:\n\
  %fc0 = load i8, ptr %env_feat, align 1\n\
  ; 'b' (98) => baseline (0), 's' (115) => sse4_2 (1)\n\
  %is_base = icmp eq i8 %fc0, 98\n\
  %is_sse = icmp eq i8 %fc0, 115\n\
  %m_sse = select i1 %is_sse, i32 1, i32 %mask_pre_feat\n\
  %m_override = select i1 %is_base, i32 0, i32 %m_sse\n\
  br label %store_features\n\
\n\
store_features:\n\
  %final_mask = phi i32 [ %mask_pre_feat, %check_env_feat ], [ %m_override, %parse_env_feat ]\n\
  store i32 %final_mask, ptr @ichor_cpu_features, align 4\n",
    );

    if !mv_functions.is_empty() {
        out.push_str(
            "  %sel_avx2_bits = and i32 %final_mask, 12\n\
  %sel_avx2 = icmp eq i32 %sel_avx2_bits, 12\n\
  %sel_sse42_bits = and i32 %final_mask, 1\n\
  %sel_sse42 = icmp ne i32 %sel_sse42_bits, 0\n",
        );
        for func in mv_functions {
            let targets = func.multiversion.as_deref().unwrap_or(&[]);
            let has_avx2 = targets.iter().any(|t| matches!(t.as_str(), "avx2" | "fma" | "avx"));
            let has_sse42 = targets.iter().any(|t| t == "sse4_2");

            let mut cur_ptr = format!("@ichor_fn_{}.baseline", func.name);
            if has_sse42 {
                let r = format!("%p_sse_{}", func.name);
                let _ = writeln!(
                    out,
                    "  {} = select i1 %sel_sse42, ptr @ichor_fn_{}.sse4_2, ptr {}",
                    r, func.name, cur_ptr
                );
                cur_ptr = r;
            }
            if has_avx2 {
                let r = format!("%p_avx2_{}", func.name);
                let _ = writeln!(
                    out,
                    "  {} = select i1 %sel_avx2, ptr @ichor_fn_{}.avx2, ptr {}",
                    r, func.name, cur_ptr
                );
                cur_ptr = r;
            }
            let _ = writeln!(
                out,
                "  store ptr {}, ptr @ichor_mv_ptr_{}, align 8",
                cur_ptr, func.name
            );
        }
    }

    out.push_str("  ret void\n}\n\n");
}

fn emit_print_helpers(out: &mut String) {
    out.push_str(
        "define internal void @ichor_print_i64(i64 noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_i64, i64 noundef %v)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_println_i64(i64 noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_i64_ln, i64 noundef %v)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_print_f64(double noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64, double noundef %v)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_println_f64(double noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64_ln, double noundef %v)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_print_f32(float noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20%d = fpext float %v to double\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64, double noundef %d)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_println_f32(float noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20%d = fpext float %v to double\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64_ln, double noundef %d)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_assert(i8 noundef %cond) nounwind {\n\
         entry:\n\
         \x20\x20%ok = icmp ne i8 %cond, 0\n\
         \x20\x20br i1 %ok, label %pass, label %fail\n\
         pass:\n\
         \x20\x20ret void\n\
         fail:\n\
         \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_assert, i64 noundef 17)\n\
         \x20\x20call void @exit(i32 noundef 101)\n\
         \x20\x20unreachable\n\
         }\n\n\
         define internal void @ichor_assert_eq(i64 noundef %a, i64 noundef %b) nounwind {\n\
         entry:\n\
         \x20\x20%ok = icmp eq i64 %a, %b\n\
         \x20\x20br i1 %ok, label %pass, label %fail\n\
         pass:\n\
         \x20\x20ret void\n\
         fail:\n\
         \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_assert_eq, i64 noundef 32)\n\
         \x20\x20call void @exit(i32 noundef 101)\n\
         \x20\x20unreachable\n\
         }\n\n\
         define internal void @ichor_panic() nounwind {\n\
         entry:\n\
         \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_panic, i64 noundef 15)\n\
         \x20\x20call void @exit(i32 noundef 101)\n\
         \x20\x20unreachable\n\
         }\n\n\
         define internal void @ichor_print_bool(i8 noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20%c = icmp ne i8 %v, 0\n\
         \x20\x20%s = select i1 %c, ptr @.str_true, ptr @.str_false\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str, ptr noundef %s)\n\
         \x20\x20ret void\n\
         }\n\n\
         define internal void @ichor_println_bool(i8 noundef %v) nounwind inlinehint {\n\
         entry:\n\
         \x20\x20%c = icmp ne i8 %v, 0\n\
         \x20\x20%s = select i1 %c, ptr @.str_true, ptr @.str_false\n\
         \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str_ln, ptr noundef %s)\n\
         \x20\x20ret void\n\
         }\n\n",
    );
}

fn llvm_type(ty: &Type) -> String {
    match ty {
        Type::I8 | Type::U8 | Type::Bool | Type::Unit | Type::Never | Type::Error => "i8".into(),
        Type::I16 | Type::U16 => "i16".into(),
        Type::I32 | Type::U32 | Type::Char => "i32".into(),
        Type::I64 | Type::U64 => "i64".into(),
        Type::F32 => "float".into(),
        Type::F64 => "double".into(),
        Type::Ref { .. }
        | Type::RawPtr { .. }
        | Type::Box(_)
        | Type::Generic { .. }
        | Type::Tuple(_)
        | Type::Slice(_)
        | Type::FnPtr { .. }
        | Type::TypeParam(_) => "ptr".into(),
        Type::Str => "{ ptr, i64 }".into(),
        Type::Struct(name) | Type::Enum(name) => format!("%struct.{}", name),
        Type::Array { elem, len } => format!("[{} x {}]", (*len).max(1), llvm_type(elem)),
        Type::Simd { elem, lanes } => format!("<{} x {}>", lanes, llvm_type(elem)),
    }
}

fn llvm_mangle_scalar(ty: &Type) -> &'static str {
    match ty {
        Type::I8 | Type::U8 | Type::Bool => "i8",
        Type::I16 | Type::U16 => "i16",
        Type::I32 | Type::U32 => "i32",
        Type::I64 | Type::U64 => "i64",
        Type::F32 => "f32",
        Type::F64 => "f64",
        _ => "i64",
    }
}

fn format_llvm_float(v: f64, ty: &Type) -> String {
    let bits = if *ty == Type::F32 {
        (v as f32 as f64).to_bits()
    } else {
        v.to_bits()
    };
    format!("0x{:016X}", bits)
}

fn bit_width(ty: &Type) -> u32 {
    match ty {
        Type::I8 | Type::U8 | Type::Bool | Type::Unit => 8,
        Type::I16 | Type::U16 => 16,
        Type::I32 | Type::U32 | Type::F32 => 32,
        Type::I64 | Type::U64 | Type::F64 => 64,
        _ => 64,
    }
}

struct FnEmitter<'a> {
    out: &'a mut String,
    mir: &'a MirProgram,
    func: &'a MirFunction,
    structs: &'a HashMap<String, StructInfo>,
    fn_sigs: &'a HashMap<String, (&'a [LocalId], &'a Type, Vec<Type>)>,
    intrinsics: &'a mut BTreeSet<String>,
    target: &'a TargetConfig,
    overflow_checks: bool,
    next_reg: usize,
}

impl<'a> FnEmitter<'a> {
    fn fresh(&mut self) -> String {
        let id = self.next_reg;
        self.next_reg += 1;
        format!("%r{}", id)
    }

    fn fast_math(&self) -> bool {
        self.func.fast_math || self.target.fast_math
    }

    fn fmf(&self) -> &'static str {
        if self.fast_math() {
            "reassoc contract "
        } else {
            ""
        }
    }

    fn layout(&self, ty: &Type) -> TypeLayout {
        layout_of(ty, &self.mir.layouts)
    }

    fn alloca_align(&self, ty: &Type) -> usize {
        let l = self.layout(ty);
        if matches!(ty, Type::Array { .. }) && l.size >= 32 {
            l.align.max(32)
        } else {
            l.align
        }
    }

    fn emit_function_named(&mut self, sym_name: &str, attr_group: &str, is_internal: bool) {
        let ret_is_agg = is_aggregate(&self.func.return_type);
        let ret_str = if self.func.return_type == Type::Unit || ret_is_agg {
            "void".to_string()
        } else {
            format!("noundef {}", llvm_type(&self.func.return_type))
        };

        let linkage = if is_internal { "internal " } else { "" };
        let _ = write!(self.out, "define {}{} @{}(", linkage, ret_str, sym_name);

        let mut param_parts = Vec::new();
        if ret_is_agg {
            let l = self.layout(&self.func.return_type);
            param_parts.push(format!(
                "ptr noalias noundef nonnull align {} dereferenceable({}) %_sret",
                l.align,
                l.size.max(1)
            ));
        }

        for &pid in &self.func.params {
            let decl = &self.func.locals[pid];
            param_parts.push(self.format_param_decl(decl));
        }

        self.out.push_str(&param_parts.join(", "));
        let _ = writeln!(self.out, ") {} {{\nentry:", attr_group);

        // Allocate stack slots for all locals
        for decl in &self.func.locals {
            let align = self.alloca_align(&decl.ty);
            let ll_ty = llvm_type(&decl.ty);
            let _ = writeln!(
                self.out,
                "  %_l{} = alloca {}, align {}",
                decl.id, ll_ty, align
            );
        }

        // Copy incoming parameters into local stack slots
        for &pid in &self.func.params {
            let decl = &self.func.locals[pid];
            let l = self.layout(&decl.ty);
            if matches!(decl.ty, Type::Simd { .. }) {
                let v = self.fresh();
                let ll = llvm_type(&decl.ty);
                let _ = writeln!(self.out, "  {} = load {}, ptr %_p{}, align {}", v, ll, decl.id, l.align);
                let _ = writeln!(self.out, "  store {} {}, ptr %_l{}, align {}", ll, v, decl.id, l.align);
            } else if is_aggregate(&decl.ty) {
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %_l{}, ptr align {} %_p{}, i64 {}, i1 false)",
                    l.align, decl.id, l.align, decl.id, l.size
                );
            } else {
                let _ = writeln!(
                    self.out,
                    "  store {} %_p{}, ptr %_l{}, align {}",
                    llvm_type(&decl.ty),
                    decl.id,
                    decl.id,
                    l.align
                );
            }
        }

        self.out.push_str("  br label %bb0\n\n");

        // Emit basic blocks
        for bb in &self.func.blocks {
            let _ = writeln!(self.out, "bb{}:", bb.id);
            for stmt in &bb.stmts {
                self.emit_stmt(stmt);
            }
            self.emit_terminator(bb);
            self.out.push('\n');
        }

        self.out.push_str("}\n\n");
    }

    fn format_param_decl(&self, decl: &LocalDecl) -> String {
        if is_aggregate(&decl.ty) {
            let l = self.layout(&decl.ty);
            return format!(
                "ptr noundef nonnull readonly align {} dereferenceable({}) %_p{}",
                l.align,
                l.size.max(1),
                decl.id
            );
        }
        match &decl.ty {
            Type::Ref { mutable, inner } => {
                let inner_l = self.layout(inner);
                let mut attrs = String::from("ptr");
                if decl.alias.noalias || *mutable {
                    attrs.push_str(" noalias");
                }
                attrs.push_str(" noundef nonnull");
                if decl.alias.readonly || !*mutable {
                    attrs.push_str(" readonly");
                }
                let deref_bytes = decl
                    .alias
                    .dereferenceable_bytes
                    .unwrap_or(inner_l.size)
                    .max(1);
                let _ = write!(
                    attrs,
                    " align {} dereferenceable({}) %_p{}",
                    inner_l.align, deref_bytes, decl.id
                );
                attrs
            }
            Type::Box(inner) => {
                let inner_l = self.layout(inner);
                let deref_bytes = decl
                    .alias
                    .dereferenceable_bytes
                    .unwrap_or(inner_l.size)
                    .max(1);
                format!(
                    "ptr noalias noundef nonnull align {} dereferenceable({}) %_p{}",
                    inner_l.align, deref_bytes, decl.id
                )
            }
            _ => format!("{} noundef %_p{}", llvm_type(&decl.ty), decl.id),
        }
    }

    fn emit_terminator(&mut self, bb: &BasicBlock) {
        match &bb.terminator {
            Terminator::Goto(target) => {
                if bb.loop_latch_target == Some(*target) {
                    let _ = writeln!(self.out, "  br label %bb{}, !llvm.loop !0", target);
                } else {
                    let _ = writeln!(self.out, "  br label %bb{}", target);
                }
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let (cval, _) = self.emit_scalar_operand(cond);
                let c1 = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp ne i8 {}, 0", c1, cval);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %bb{}, label %bb{}",
                    c1, then_bb, else_bb
                );
            }
            Terminator::Return(opt) => {
                if self.func.return_type == Type::Unit {
                    self.out.push_str("  ret void\n");
                } else if matches!(self.func.return_type, Type::Simd { .. }) {
                    if let Some(op) = opt {
                        let (v, ty) = self.emit_value_operand(op);
                        let l = self.layout(&ty);
                        let _ = writeln!(
                            self.out,
                            "  store {} {}, ptr %_sret, align {}",
                            llvm_type(&ty),
                            v,
                            l.align
                        );
                    }
                    self.out.push_str("  ret void\n");
                } else if is_aggregate(&self.func.return_type) {
                    if let Some(op) = opt {
                        let (src_ptr, ty) = self.emit_aggregate_ptr(op);
                        let l = self.layout(&ty);
                        let _ = writeln!(
                            self.out,
                            "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %_sret, ptr align {} {}, i64 {}, i1 false)",
                            l.align, l.align, src_ptr, l.size
                        );
                    }
                    self.out.push_str("  ret void\n");
                } else if let Some(op) = opt {
                    let (v, _) = self.emit_scalar_operand(op);
                    let _ = writeln!(
                        self.out,
                        "  ret {} {}",
                        llvm_type(&self.func.return_type),
                        v
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  ret {} zeroinitializer",
                        llvm_type(&self.func.return_type)
                    );
                }
            }
            Terminator::Unreachable => {
                if self.func.return_type == Type::Unit {
                    self.out.push_str("  ret void\n");
                } else {
                    self.out.push_str("  unreachable\n");
                }
            }
        }
    }

    fn emit_stmt(&mut self, stmt: &MirStmt) {
        match stmt {
            MirStmt::Drop { place, ty, shallow } => {
                let (ptr, _) = self.emit_place_ptr(place);
                if *shallow {
                    self.emit_shallow_box_drop_ptr(&ptr);
                } else {
                    self.emit_drop_ptr(&ptr, ty);
                }
            }
            MirStmt::Call { dest, callee, args } => {
                self.emit_call(*dest, callee, args);
            }
            MirStmt::CallIndirect { .. } => {}
            MirStmt::SimdStore {
                base_ptr,
                offset,
                mask,
                value,
                arr_len,
                vec_ty,
            } => {
                self.emit_simd_store(base_ptr, offset, mask.as_ref(), value, *arr_len, vec_ty);
            }
            MirStmt::BoundsCheck { index, len } => {
                let idx_i64 = self.emit_offset_as_i64(index);
                self.emit_index_bounds_check(&idx_i64, *len);
            }
            MirStmt::Assign(place, rval) => {
                let (dst_ptr, dst_ty) = self.emit_place_ptr(place);
                self.emit_rvalue_into(&dst_ptr, &dst_ty, rval);
            }
        }
    }

    fn emit_bounds_check(&mut self, off_i64: &str, max_inclusive: usize) {
        let uid = self.next_reg;
        self.next_reg += 1;
        let trap_bb = format!("simd_oob_{}", uid);
        let ok_bb = format!("simd_ok_{}", uid);
        let oob = self.fresh();
        let _ = writeln!(
            self.out,
            "  {} = icmp ugt i64 {}, {}",
            oob, off_i64, max_inclusive
        );
        let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", oob, trap_bb, ok_bb);
        let _ = writeln!(self.out, "{}:", trap_bb);
        self.out.push_str("  call void @llvm.trap()\n  unreachable\n");
        let _ = writeln!(self.out, "{}:", ok_bb);
    }

    fn emit_index_bounds_check(&mut self, idx_i64: &str, len: usize) {
        let uid = self.next_reg;
        self.next_reg += 1;
        let trap_bb = format!("idx_oob_{}", uid);
        let ok_bb = format!("idx_ok_{}", uid);
        let oob = self.fresh();
        let _ = writeln!(self.out, "  {} = icmp uge i64 {}, {}", oob, idx_i64, len);
        let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", oob, trap_bb, ok_bb);
        let _ = writeln!(self.out, "{}:", trap_bb);
        self.out.push_str("  call void @llvm.trap()\n  unreachable\n");
        let _ = writeln!(self.out, "{}:", ok_bb);
    }

    fn emit_checked_int_op(
        &mut self,
        op_prefix: &str,
        ty: &Type,
        lv: &str,
        rv: &str,
    ) -> String {
        let ll_ty = llvm_type(ty);
        let intr_name = format!("@llvm.{}.with.overflow.{}", op_prefix, ll_ty);
        self.intrinsics.insert(format!(
            "declare {{ {}, i1 }} {}({}, {})",
            ll_ty, intr_name, ll_ty, ll_ty
        ));
        let pair = self.fresh();
        let val = self.fresh();
        let ovf = self.fresh();
        let uid = self.next_reg;
        self.next_reg += 1;
        let trap_bb = format!("ovf_trap_{}", uid);
        let ok_bb = format!("ovf_ok_{}", uid);
        let _ = writeln!(
            self.out,
            "  {} = call {{ {}, i1 }} {}({} {}, {} {})",
            pair, ll_ty, intr_name, ll_ty, lv, ll_ty, rv
        );
        let _ = writeln!(self.out, "  {} = extractvalue {{ {}, i1 }} {}, 0", val, ll_ty, pair);
        let _ = writeln!(self.out, "  {} = extractvalue {{ {}, i1 }} {}, 1", ovf, ll_ty, pair);
        let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", ovf, trap_bb, ok_bb);
        let _ = writeln!(self.out, "{}:", trap_bb);
        self.out.push_str("  call void @llvm.trap()\n  unreachable\n");
        let _ = writeln!(self.out, "{}:", ok_bb);
        val
    }

    fn emit_offset_as_i64(&mut self, offset: &Operand) -> String {
        let (val, ty) = self.emit_scalar_operand(offset);
        if matches!(ty, Type::I64 | Type::U64) {
            return val;
        }
        let r = self.fresh();
        let op = if ty.is_unsigned() { "zext" } else { "sext" };
        let _ = writeln!(self.out, "  {} = {} {} {} to i64", r, op, llvm_type(&ty), val);
        r
    }

    fn emit_simd_store(
        &mut self,
        base_ptr: &Operand,
        offset: &Operand,
        mask: Option<&Operand>,
        value: &Operand,
        arr_len: usize,
        vec_ty: &Type,
    ) {
        let (elem, lanes) = vec_ty.simd_parts().expect("simd vec_ty");
        let (ptr_val, _) = self.emit_scalar_operand(base_ptr);
        let off_i64 = self.emit_offset_as_i64(offset);
        let (vec_val, _) = self.emit_value_operand(value);
        let max_off = arr_len.saturating_sub(lanes);
        self.emit_bounds_check(&off_i64, max_off);

        let elem_ll = llvm_type(elem);
        let elem_l = self.layout(elem);
        let vec_ll = llvm_type(vec_ty);
        let gep = self.fresh();
        let _ = writeln!(
            self.out,
            "  {} = getelementptr inbounds {}, ptr {}, i64 {}",
            gep, elem_ll, ptr_val, off_i64
        );

        if let Some(mask_op) = mask {
            let (m_i8, _) = self.emit_value_operand(mask_op);
            let m_i1 = self.fresh();
            let _ = writeln!(
                self.out,
                "  {} = icmp ne <{} x i8> {}, zeroinitializer",
                m_i1, lanes, m_i8
            );
            let intr = format!("@llvm.masked.store.v{}{}.p0", lanes, llvm_mangle_scalar(elem));
            self.intrinsics.insert(format!(
                "declare void {}({}, ptr, i32 immarg, <{} x i1>)",
                intr, vec_ll, lanes
            ));
            let _ = writeln!(
                self.out,
                "  call void {}({} {}, ptr {}, i32 {}, <{} x i1> {})",
                intr, vec_ll, vec_val, gep, elem_l.align, lanes, m_i1
            );
        } else {
            let _ = writeln!(
                self.out,
                "  store {} {}, ptr {}, align {}",
                vec_ll, vec_val, gep, elem_l.align
            );
        }
    }

    fn emit_simd_op(&mut self, dst_ptr: &str, dst_ty: &Type, op: &SimdOp) {
        match op {
            SimdOp::Splat { value, vec_ty } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (v, _) = self.emit_scalar_operand(value);
                let vec_ll = llvm_type(vec_ty);
                let elem_ll = llvm_type(elem);
                let t1 = self.fresh();
                let t2 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = insertelement {} poison, {} {}, i32 0",
                    t1, vec_ll, elem_ll, v
                );
                let _ = writeln!(
                    self.out,
                    "  {} = shufflevector {} {}, {} poison, <{} x i32> zeroinitializer",
                    t2, vec_ll, t1, vec_ll, lanes
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, t2, dst_ptr, l.align);
            }
            SimdOp::FromArray { array, vec_ty } => {
                let (arr_ptr, _) = self.emit_aggregate_ptr(array);
                let vec_ll = llvm_type(vec_ty);
                let (elem, _) = vec_ty.simd_parts().expect("simd");
                let elem_l = self.layout(elem);
                let v = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = load {}, ptr {}, align {}",
                    v, vec_ll, arr_ptr, elem_l.align
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, v, dst_ptr, l.align);
            }
            SimdOp::ToArray { vector, vec_ty } => {
                let (v, _) = self.emit_value_operand(vector);
                let vec_ll = llvm_type(vec_ty);
                let (elem, _) = vec_ty.simd_parts().expect("simd");
                let elem_l = self.layout(elem);
                let _ = writeln!(
                    self.out,
                    "  store {} {}, ptr {}, align {}",
                    vec_ll, v, dst_ptr, elem_l.align
                );
            }
            SimdOp::Extract {
                vector,
                lane,
                vec_ty,
            } => {
                let (_, lanes) = vec_ty.simd_parts().expect("simd");
                let (v, _) = self.emit_value_operand(vector);
                let idx_i64 = self.emit_offset_as_i64(lane);
                self.emit_bounds_check(&idx_i64, lanes - 1);
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = extractelement {} {}, i64 {}",
                    r,
                    llvm_type(vec_ty),
                    v,
                    idx_i64
                );
                let l = self.layout(dst_ty);
                let _ = writeln!(
                    self.out,
                    "  store {} {}, ptr {}, align {}",
                    llvm_type(dst_ty),
                    r,
                    dst_ptr,
                    l.align
                );
            }
            SimdOp::Insert {
                vector,
                lane,
                value,
                vec_ty,
            } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (v, _) = self.emit_value_operand(vector);
                let idx_i64 = self.emit_offset_as_i64(lane);
                let (val, _) = self.emit_scalar_operand(value);
                self.emit_bounds_check(&idx_i64, lanes - 1);
                let r = self.fresh();
                let vec_ll = llvm_type(vec_ty);
                let _ = writeln!(
                    self.out,
                    "  {} = insertelement {} {}, {} {}, i64 {}",
                    r,
                    vec_ll,
                    v,
                    llvm_type(elem),
                    val,
                    idx_i64
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, r, dst_ptr, l.align);
            }
            SimdOp::Fma { a, b, c, vec_ty } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (av, _) = self.emit_value_operand(a);
                let (bv, _) = self.emit_value_operand(b);
                let (cv, _) = self.emit_value_operand(c);
                let vec_ll = llvm_type(vec_ty);
                let intr = format!("@llvm.fma.v{}{}", lanes, llvm_mangle_scalar(elem));
                self.intrinsics.insert(format!(
                    "declare {} {}({}, {}, {})",
                    vec_ll, intr, vec_ll, vec_ll, vec_ll
                ));
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call {} {}({} {}, {} {}, {} {})",
                    r, vec_ll, intr, vec_ll, av, vec_ll, bv, vec_ll, cv
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, r, dst_ptr, l.align);
            }
            SimdOp::Cmp {
                op: cmp_op,
                lhs,
                rhs,
                vec_ty,
            } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (lv, _) = self.emit_value_operand(lhs);
                let (rv, _) = self.emit_value_operand(rhs);
                let vec_ll = llvm_type(vec_ty);
                let c1 = self.fresh();
                if elem.is_float() {
                    let pred = match cmp_op {
                        BinaryOp::Eq => "oeq",
                        BinaryOp::Ne => "one",
                        BinaryOp::Lt => "olt",
                        BinaryOp::Le => "ole",
                        BinaryOp::Gt => "ogt",
                        BinaryOp::Ge => "oge",
                        _ => "oeq",
                    };
                    let _ = writeln!(self.out, "  {} = fcmp {} {} {}, {}", c1, pred, vec_ll, lv, rv);
                } else {
                    let is_u = elem.is_unsigned() || *elem == Type::Bool;
                    let pred = match (cmp_op, is_u) {
                        (BinaryOp::Eq, _) => "eq",
                        (BinaryOp::Ne, _) => "ne",
                        (BinaryOp::Lt, true) => "ult",
                        (BinaryOp::Le, true) => "ule",
                        (BinaryOp::Gt, true) => "ugt",
                        (BinaryOp::Ge, true) => "uge",
                        (BinaryOp::Lt, false) => "slt",
                        (BinaryOp::Le, false) => "sle",
                        (BinaryOp::Gt, false) => "sgt",
                        (BinaryOp::Ge, false) => "sge",
                        _ => "eq",
                    };
                    let _ = writeln!(self.out, "  {} = icmp {} {} {}, {}", c1, pred, vec_ll, lv, rv);
                }
                let m_i8 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = zext <{} x i1> {} to <{} x i8>",
                    m_i8, lanes, c1, lanes
                );
                let l = self.layout(dst_ty);
                let _ = writeln!(
                    self.out,
                    "  store <{} x i8> {}, ptr {}, align {}",
                    lanes, m_i8, dst_ptr, l.align
                );
            }
            SimdOp::Select {
                mask,
                on_true,
                on_false,
                vec_ty,
            } => {
                let (_, lanes) = vec_ty.simd_parts().expect("simd");
                let (m_i8, _) = self.emit_value_operand(mask);
                let (tv, _) = self.emit_value_operand(on_true);
                let (fv, _) = self.emit_value_operand(on_false);
                let m_i1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp ne <{} x i8> {}, zeroinitializer",
                    m_i1, lanes, m_i8
                );
                let vec_ll = llvm_type(vec_ty);
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = select <{} x i1> {}, {} {}, {} {}",
                    r, lanes, m_i1, vec_ll, tv, vec_ll, fv
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, r, dst_ptr, l.align);
            }
            SimdOp::MaskAny { mask, lanes } => {
                let (m_i8, _) = self.emit_value_operand(mask);
                let m_i1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp ne <{} x i8> {}, zeroinitializer",
                    m_i1, lanes, m_i8
                );
                let intr = format!("@llvm.vector.reduce.or.v{}i1", lanes);
                self.intrinsics
                    .insert(format!("declare i1 {}(<{} x i1>)", intr, lanes));
                let b1 = self.fresh();
                let b8 = self.fresh();
                let _ = writeln!(self.out, "  {} = call i1 {}(<{} x i1> {})", b1, intr, lanes, m_i1);
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", b8, b1);
                let _ = writeln!(self.out, "  store i8 {}, ptr {}, align 1", b8, dst_ptr);
            }
            SimdOp::MaskAll { mask, lanes } => {
                let (m_i8, _) = self.emit_value_operand(mask);
                let m_i1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp ne <{} x i8> {}, zeroinitializer",
                    m_i1, lanes, m_i8
                );
                let intr = format!("@llvm.vector.reduce.and.v{}i1", lanes);
                self.intrinsics
                    .insert(format!("declare i1 {}(<{} x i1>)", intr, lanes));
                let b1 = self.fresh();
                let b8 = self.fresh();
                let _ = writeln!(self.out, "  {} = call i1 {}(<{} x i1> {})", b1, intr, lanes, m_i1);
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", b8, b1);
                let _ = writeln!(self.out, "  store i8 {}, ptr {}, align 1", b8, dst_ptr);
            }
            SimdOp::MaskBitmask { mask, lanes } => {
                let (m_i8, _) = self.emit_value_operand(mask);
                let m_i1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp ne <{} x i8> {}, zeroinitializer",
                    m_i1, lanes, m_i8
                );
                let bits = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = bitcast <{} x i1> {} to i{}",
                    bits, lanes, m_i1, lanes
                );
                let out64 = if *lanes < 64 {
                    let z = self.fresh();
                    let _ = writeln!(self.out, "  {} = zext i{} {} to i64", z, lanes, bits);
                    z
                } else {
                    bits
                };
                let _ = writeln!(self.out, "  store i64 {}, ptr {}, align 8", out64, dst_ptr);
            }
            SimdOp::Reduce {
                op: rop,
                vector,
                vec_ty,
            } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (v, _) = self.emit_value_operand(vector);
                let vec_ll = llvm_type(vec_ty);
                let elem_ll = llvm_type(elem);
                let mangle = format!("v{}{}", lanes, llvm_mangle_scalar(elem));
                let r = self.fresh();
                if elem.is_float() {
                    match rop {
                        SimdReduceOp::Add => {
                            let intr = format!("@llvm.vector.reduce.fadd.{}", mangle);
                            self.intrinsics.insert(format!(
                                "declare {} {}({}, {})",
                                elem_ll, intr, elem_ll, vec_ll
                            ));
                            let fmf = self.fmf();
                            let _ = writeln!(
                                self.out,
                                "  {} = call {}{} {}({} -0.0, {} {})",
                                r, fmf, elem_ll, intr, elem_ll, vec_ll, v
                            );
                        }
                        SimdReduceOp::Mul => {
                            let intr = format!("@llvm.vector.reduce.fmul.{}", mangle);
                            self.intrinsics.insert(format!(
                                "declare {} {}({}, {})",
                                elem_ll, intr, elem_ll, vec_ll
                            ));
                            let fmf = self.fmf();
                            let _ = writeln!(
                                self.out,
                                "  {} = call {}{} {}({} 1.0, {} {})",
                                r, fmf, elem_ll, intr, elem_ll, vec_ll, v
                            );
                        }
                        SimdReduceOp::Min => {
                            let intr = format!("@llvm.vector.reduce.fmin.{}", mangle);
                            self.intrinsics
                                .insert(format!("declare {} {}({})", elem_ll, intr, vec_ll));
                            let _ = writeln!(self.out, "  {} = call {} {}({} {})", r, elem_ll, intr, vec_ll, v);
                        }
                        SimdReduceOp::Max => {
                            let intr = format!("@llvm.vector.reduce.fmax.{}", mangle);
                            self.intrinsics
                                .insert(format!("declare {} {}({})", elem_ll, intr, vec_ll));
                            let _ = writeln!(self.out, "  {} = call {} {}({} {})", r, elem_ll, intr, vec_ll, v);
                        }
                        _ => unreachable!(),
                    }
                } else {
                    let is_u = elem.is_unsigned();
                    let kind = match (rop, is_u) {
                        (SimdReduceOp::Add, _) => "add",
                        (SimdReduceOp::Mul, _) => "mul",
                        (SimdReduceOp::Min, true) => "umin",
                        (SimdReduceOp::Min, false) => "smin",
                        (SimdReduceOp::Max, true) => "umax",
                        (SimdReduceOp::Max, false) => "smax",
                        (SimdReduceOp::And, _) => "and",
                        (SimdReduceOp::Or, _) => "or",
                        (SimdReduceOp::Xor, _) => "xor",
                    };
                    let intr = format!("@llvm.vector.reduce.{}.{}", kind, mangle);
                    self.intrinsics
                        .insert(format!("declare {} {}({})", elem_ll, intr, vec_ll));
                    let _ = writeln!(self.out, "  {} = call {} {}({} {})", r, elem_ll, intr, vec_ll, v);
                }
                let l = self.layout(elem);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", elem_ll, r, dst_ptr, l.align);
            }
            SimdOp::Shuffle {
                a,
                b,
                indices,
                vec_ty,
            } => {
                let (av, _) = self.emit_value_operand(a);
                let (bv, _) = self.emit_value_operand(b);
                let vec_ll = llvm_type(vec_ty);
                let mask_str: Vec<String> = indices.iter().map(|i| format!("i32 {}", i)).collect();
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = shufflevector {} {}, {} {}, <{} x i32> <{}>",
                    r,
                    vec_ll,
                    av,
                    vec_ll,
                    bv,
                    indices.len(),
                    mask_str.join(", ")
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, r, dst_ptr, l.align);
            }
            SimdOp::Load {
                base_ptr,
                offset,
                arr_len,
                vec_ty,
            } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (ptr_val, _) = self.emit_scalar_operand(base_ptr);
                let off_i64 = self.emit_offset_as_i64(offset);
                let max_off = arr_len.saturating_sub(lanes);
                self.emit_bounds_check(&off_i64, max_off);

                let elem_ll = llvm_type(elem);
                let elem_l = self.layout(elem);
                let vec_ll = llvm_type(vec_ty);
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds {}, ptr {}, i64 {}",
                    gep, elem_ll, ptr_val, off_i64
                );
                let v = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = load {}, ptr {}, align {}",
                    v, vec_ll, gep, elem_l.align
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, v, dst_ptr, l.align);
            }
            SimdOp::MaskedLoad {
                base_ptr,
                offset,
                mask,
                default,
                arr_len,
                vec_ty,
            } => {
                let (elem, lanes) = vec_ty.simd_parts().expect("simd");
                let (ptr_val, _) = self.emit_scalar_operand(base_ptr);
                let off_i64 = self.emit_offset_as_i64(offset);
                let (m_i8, _) = self.emit_value_operand(mask);
                let (def_v, _) = self.emit_value_operand(default);
                let max_off = arr_len.saturating_sub(lanes);
                self.emit_bounds_check(&off_i64, max_off);

                let elem_ll = llvm_type(elem);
                let elem_l = self.layout(elem);
                let vec_ll = llvm_type(vec_ty);
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds {}, ptr {}, i64 {}",
                    gep, elem_ll, ptr_val, off_i64
                );
                let m_i1 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp ne <{} x i8> {}, zeroinitializer",
                    m_i1, lanes, m_i8
                );
                let intr = format!("@llvm.masked.load.v{}{}.p0", lanes, llvm_mangle_scalar(elem));
                self.intrinsics.insert(format!(
                    "declare {} {}(ptr, i32 immarg, <{} x i1>, {})",
                    vec_ll, intr, lanes, vec_ll
                ));
                let v = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call {} {}(ptr {}, i32 {}, <{} x i1> {}, {} {})",
                    v, vec_ll, intr, gep, elem_l.align, lanes, m_i1, vec_ll, def_v
                );
                let l = self.layout(vec_ty);
                let _ = writeln!(self.out, "  store {} {}, ptr {}, align {}", vec_ll, v, dst_ptr, l.align);
            }
            SimdOp::CpuFeature(feat) => {
                let bit = match feat.as_str() {
                    "sse4_2" => 1u32,
                    "avx" => 2u32,
                    "fma" => 4u32,
                    "avx2" => 8u32,
                    "bmi1" => 16u32,
                    "bmi2" => 32u32,
                    _ => 0u32,
                };
                let fval = self.fresh();
                let masked = self.fresh();
                let cmp = self.fresh();
                let res = self.fresh();
                let _ = writeln!(self.out, "  {} = load i32, ptr @ichor_cpu_features, align 4", fval);
                let _ = writeln!(self.out, "  {} = and i32 {}, {}", masked, fval, bit);
                let _ = writeln!(self.out, "  {} = icmp ne i32 {}, 0", cmp, masked);
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", res, cmp);
                let _ = writeln!(self.out, "  store i8 {}, ptr {}, align 1", res, dst_ptr);
            }
        }
    }

    fn emit_shallow_box_drop_ptr(&mut self, slot_ptr: &str) {
        let heap_ptr = self.fresh();
        let _ = writeln!(
            self.out,
            "  {} = load ptr, ptr {}, align 8",
            heap_ptr, slot_ptr
        );
        let _ = writeln!(self.out, "  call void @free(ptr noundef {})", heap_ptr);
    }

    fn emit_drop_ptr(&mut self, slot_ptr: &str, ty: &Type) {
        match ty {
            Type::Box(inner) => {
                let heap_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = load ptr, ptr {}, align 8",
                    heap_ptr, slot_ptr
                );
                if inner.needs_drop(self.structs) {
                    self.emit_drop_ptr(&heap_ptr, inner);
                }
                let _ = writeln!(self.out, "  call void @free(ptr noundef {})", heap_ptr);
            }
            Type::Struct(name) => {
                if let Some(sl) = self.mir.layouts.get(name).cloned() {
                    for (idx, field) in sl.fields.iter().enumerate() {
                        if field.ty.needs_drop(self.structs) {
                            let fptr = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {} = getelementptr inbounds %struct.{}, ptr {}, i32 0, i32 {}",
                                fptr, name, slot_ptr, idx
                            );
                            self.emit_drop_ptr(&fptr, &field.ty);
                        }
                    }
                }
            }
            Type::Array { elem, len } => {
                if elem.needs_drop(self.structs) {
                    let arr_ll_ty = llvm_type(ty);
                    for i in 0..*len {
                        let eptr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}",
                            eptr, arr_ll_ty, slot_ptr, i
                        );
                        self.emit_drop_ptr(&eptr, elem);
                    }
                }
            }
            _ => {}
        }
    }

    fn emit_call(&mut self, dest: Option<LocalId>, callee: &str, args: &[Operand]) {
        if callee == "assert" {
            let (v, _) = self.emit_scalar_operand(&args[0]);
            let _ = writeln!(self.out, "  call void @ichor_assert(i8 noundef {})", v);
            return;
        }
        if callee == "assert_eq" {
            let (a, _) = self.emit_scalar_operand(&args[0]);
            let (b, _) = self.emit_scalar_operand(&args[1]);
            let _ = writeln!(
                self.out,
                "  call void @ichor_assert_eq(i64 noundef {}, i64 noundef {})",
                a, b
            );
            return;
        }
        if callee == "panic" {
            let _ = writeln!(self.out, "  call void @ichor_panic()");
            return;
        }

        // Built-in print intrinsics
        let builtin = match callee {
            "print_i64" => Some(("@ichor_print_i64", "i64")),
            "println_i64" => Some(("@ichor_println_i64", "i64")),
            "print_f64" => Some(("@ichor_print_f64", "double")),
            "println_f64" => Some(("@ichor_println_f64", "double")),
            "print_f32" => Some(("@ichor_print_f32", "float")),
            "println_f32" => Some(("@ichor_println_f32", "float")),
            "print_bool" => Some(("@ichor_print_bool", "i8")),
            "println_bool" => Some(("@ichor_println_bool", "i8")),
            _ => None,
        };
        if let Some((sym, arg_ll_ty)) = builtin {
            let (v, _) = self.emit_scalar_operand(&args[0]);
            let _ = writeln!(self.out, "  call void {}({} noundef {})", sym, arg_ll_ty, v);
            return;
        }

        let (_, ret_ty, param_tys) = self
            .fn_sigs
            .get(callee)
            .cloned()
            .expect("callee signature exists");
        let ret_is_agg = is_aggregate(ret_ty);

        let mut call_args = Vec::new();
        if ret_is_agg {
            let l = self.layout(ret_ty);
            let sret_ptr = if let Some(d) = dest {
                format!("%_l{}", d)
            } else {
                let tmp = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = alloca {}, align {}",
                    tmp,
                    llvm_type(ret_ty),
                    l.align
                );
                tmp
            };
            call_args.push(format!("ptr noundef nonnull align {} {}", l.align, sret_ptr));
        }

        for (arg, pty) in args.iter().zip(param_tys.iter()) {
            if is_aggregate(pty) {
                let (aptr, _) = self.emit_aggregate_ptr(arg);
                let l = self.layout(pty);
                call_args.push(format!("ptr noundef nonnull align {} {}", l.align, aptr));
            } else {
                let (aval, _) = self.emit_scalar_operand(arg);
                call_args.push(format!("{} noundef {}", llvm_type(pty), aval));
            }
        }

        if *ret_ty == Type::Unit || ret_is_agg {
            let _ = writeln!(
                self.out,
                "  call void @ichor_fn_{}({})",
                callee,
                call_args.join(", ")
            );
        } else {
            let r = self.fresh();
            let ll_ret = llvm_type(ret_ty);
            let _ = writeln!(
                self.out,
                "  {} = call {} @ichor_fn_{}({})",
                r,
                ll_ret,
                callee,
                call_args.join(", ")
            );
            if let Some(d) = dest {
                let l = self.layout(ret_ty);
                let _ = writeln!(
                    self.out,
                    "  store {} {}, ptr %_l{}, align {}",
                    ll_ret, r, d, l.align
                );
            }
        }
    }

    fn emit_rvalue_into(&mut self, dst_ptr: &str, dst_ty: &Type, rval: &Rvalue) {
        match rval {
            Rvalue::Use(op) => {
                if matches!(dst_ty, Type::Simd { .. }) {
                    let (v, _) = self.emit_value_operand(op);
                    let l = self.layout(dst_ty);
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        llvm_type(dst_ty),
                        v,
                        dst_ptr,
                        l.align
                    );
                } else if is_aggregate(dst_ty) {
                    let (src_ptr, _) = self.emit_aggregate_ptr(op);
                    if src_ptr != dst_ptr {
                        let l = self.layout(dst_ty);
                        let _ = writeln!(
                            self.out,
                            "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                            l.align, dst_ptr, l.align, src_ptr, l.size
                        );
                    }
                } else if *dst_ty != Type::Unit {
                    let (val, _) = self.emit_scalar_operand(op);
                    let l = self.layout(dst_ty);
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        llvm_type(dst_ty),
                        val,
                        dst_ptr,
                        l.align
                    );
                }
            }
            Rvalue::Unary(op, inner) => {
                let (v, ty) = self.emit_value_operand(inner);
                let ll = llvm_type(&ty);
                let fmf = self.fmf();
                let res = match op {
                    UnaryOp::Neg => {
                        if ty.is_float()
                            || matches!(&ty, Type::Simd { elem, .. } if elem.is_float())
                        {
                            let r = self.fresh();
                            let _ = writeln!(self.out, "  {} = fneg {}{} {}", r, fmf, ll, v);
                            r
                        } else if matches!(&ty, Type::Simd { .. }) {
                            let r = self.fresh();
                            let _ = writeln!(self.out, "  {} = sub {} zeroinitializer, {}", r, ll, v);
                            r
                        } else if self.overflow_checks && ty.is_integer() {
                            let prefix = if ty.is_unsigned() { "usub" } else { "ssub" };
                            self.emit_checked_int_op(prefix, &ty, "0", &v)
                        } else {
                            let r = self.fresh();
                            let _ = writeln!(self.out, "  {} = sub {} 0, {}", r, ll, v);
                            r
                        }
                    }
                    UnaryOp::Not => {
                        let r = self.fresh();
                        if ty == Type::Bool {
                            let _ = writeln!(self.out, "  {} = xor i8 {}, 1", r, v);
                        } else if let Type::Simd { elem, lanes } = &ty {
                            let c = if **elem == Type::Bool { "1" } else { "-1" };
                            let elem_ll = llvm_type(elem);
                            let items: Vec<String> =
                                (0..*lanes).map(|_| format!("{} {}", elem_ll, c)).collect();
                            let _ = writeln!(
                                self.out,
                                "  {} = xor {} {}, <{}>",
                                r,
                                ll,
                                v,
                                items.join(", ")
                            );
                        } else {
                            let _ = writeln!(self.out, "  {} = xor {} {}, -1", r, ll, v);
                        }
                        r
                    }
                    UnaryOp::BitNot => {
                        let r = self.fresh();
                        let _ = writeln!(self.out, "  {} = xor {} {}, -1", r, ll, v);
                        r
                    }
                };
                let l = self.layout(dst_ty);
                let _ = writeln!(
                    self.out,
                    "  store {} {}, ptr {}, align {}",
                    llvm_type(dst_ty),
                    res,
                    dst_ptr,
                    l.align
                );
            }
            Rvalue::Binary(op, lhs, rhs) => {
                let (lv, lty) = self.emit_value_operand(lhs);
                let (rv, _) = self.emit_value_operand(rhs);
                let res = self.emit_binary_op(*op, &lty, &lv, &rv);
                let l = self.layout(dst_ty);
                let _ = writeln!(
                    self.out,
                    "  store {} {}, ptr {}, align {}",
                    llvm_type(dst_ty),
                    res,
                    dst_ptr,
                    l.align
                );
            }
            Rvalue::Ref { place, .. } => {
                let (p, _) = self.emit_place_ptr(place);
                let _ = writeln!(self.out, "  store ptr {}, ptr {}, align 8", p, dst_ptr);
            }
            Rvalue::Cast(op, target_ty) => {
                let (v, src_ty) = self.emit_scalar_operand(op);
                let cast_val = self.emit_cast(&v, &src_ty, target_ty);
                let l = self.layout(target_ty);
                let _ = writeln!(
                    self.out,
                    "  store {} {}, ptr {}, align {}",
                    llvm_type(target_ty),
                    cast_val,
                    dst_ptr,
                    l.align
                );
            }
            Rvalue::BoxNew { value, inner_ty } => {
                let l = self.layout(inner_ty);
                let heap_ptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call noalias ptr @malloc(i64 noundef {})",
                    heap_ptr,
                    l.size.max(1)
                );
                if matches!(inner_ty, Type::Simd { .. }) {
                    let (v, _) = self.emit_value_operand(value);
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        llvm_type(inner_ty),
                        v,
                        heap_ptr,
                        l.align
                    );
                } else if is_aggregate(inner_ty) {
                    let (src_ptr, _) = self.emit_aggregate_ptr(value);
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                        l.align, heap_ptr, l.align, src_ptr, l.size
                    );
                } else {
                    let (v, _) = self.emit_scalar_operand(value);
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        llvm_type(inner_ty),
                        v,
                        heap_ptr,
                        l.align
                    );
                }
                let _ = writeln!(self.out, "  store ptr {}, ptr {}, align 8", heap_ptr, dst_ptr);
            }
            Rvalue::StructInit { name, fields } => {
                if let Some(sl) = self.mir.layouts.get(name).cloned() {
                    let is_packed = sl.repr == ichor_ast::ReprKind::Packed;
                    for (fname, fop) in fields {
                        if let Some((idx, fl)) = sl
                            .fields
                            .iter()
                            .enumerate()
                            .find(|(_, f)| f.name == *fname)
                        {
                            let fptr = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {} = getelementptr inbounds %struct.{}, ptr {}, i32 0, i32 {}",
                                fptr, name, dst_ptr, idx
                            );
                            if is_packed && !is_aggregate(&fl.ty) && fl.ty != Type::Unit {
                                let (val, _) = self.emit_scalar_operand(fop);
                                let _ = writeln!(
                                    self.out,
                                    "  store {} {}, ptr {}, align 1",
                                    llvm_type(&fl.ty),
                                    val,
                                    fptr
                                );
                            } else {
                                self.emit_rvalue_into(&fptr, &fl.ty, &Rvalue::Use(fop.clone()));
                            }
                        }
                    }
                }
            }
            Rvalue::ArrayInit { elems, elem_ty } => {
                let len = elems.len().max(1);
                let arr_ll = format!("[{} x {}]", len, llvm_type(elem_ty));
                for (i, e) in elems.iter().enumerate() {
                    let eptr = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}",
                        eptr, arr_ll, dst_ptr, i
                    );
                    self.emit_rvalue_into(&eptr, elem_ty, &Rvalue::Use(e.clone()));
                }
            }
            Rvalue::ArrayRepeat {
                value,
                len,
                elem_ty,
            } => {
                if *len == 0 {
                    return;
                }
                let arr_ll = format!("[{} x {}]", len, llvm_type(elem_ty));
                let elem_l = self.layout(elem_ty);
                let val_repr = if is_aggregate(elem_ty) && !matches!(elem_ty, Type::Simd { .. }) {
                    let (p, _) = self.emit_aggregate_ptr(value);
                    p
                } else {
                    let (v, _) = self.emit_value_operand(value);
                    v
                };

                let uid = self.next_reg;
                self.next_reg += 1;
                let loop_hdr = format!("rep_hdr_{}", uid);
                let loop_exit = format!("rep_exit_{}", uid);
                let idx_alloca = self.fresh();
                let _ = writeln!(self.out, "  {} = alloca i64, align 8", idx_alloca);
                let _ = writeln!(self.out, "  store i64 0, ptr {}, align 8", idx_alloca);
                let _ = writeln!(self.out, "  br label %{}", loop_hdr);

                let _ = writeln!(self.out, "{}:", loop_hdr);
                let cur = self.fresh();
                let _ = writeln!(self.out, "  {} = load i64, ptr {}, align 8", cur, idx_alloca);
                let eptr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}",
                    eptr, arr_ll, dst_ptr, cur
                );
                if is_aggregate(elem_ty) && !matches!(elem_ty, Type::Simd { .. }) {
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                        elem_l.align, eptr, elem_l.align, val_repr, elem_l.size
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        llvm_type(elem_ty),
                        val_repr,
                        eptr,
                        elem_l.align
                    );
                }
                let next_i = self.fresh();
                let _ = writeln!(self.out, "  {} = add i64 {}, 1", next_i, cur);
                let _ = writeln!(self.out, "  store i64 {}, ptr {}, align 8", next_i, idx_alloca);
                let cmp = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp ult i64 {}, {}", cmp, next_i, len);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}, !llvm.loop !0",
                    cmp, loop_hdr, loop_exit
                );
                let _ = writeln!(self.out, "{}:", loop_exit);
            }
            Rvalue::SimdOp(sop) => {
                self.emit_simd_op(dst_ptr, dst_ty, sop);
            }
        }
    }

    fn emit_binary_op(&mut self, op: BinaryOp, ty: &Type, lv: &str, rv: &str) -> String {
        let res = self.fresh();
        let ll_ty = llvm_type(ty);
        let fmf = self.fmf();
        let is_float =
            ty.is_float() || matches!(ty, Type::Simd { elem, .. } if elem.is_float());
        if is_float {
            match op {
                BinaryOp::Add => {
                    let _ = writeln!(self.out, "  {} = fadd {}{} {}, {}", res, fmf, ll_ty, lv, rv);
                    return res;
                }
                BinaryOp::Sub => {
                    let _ = writeln!(self.out, "  {} = fsub {}{} {}, {}", res, fmf, ll_ty, lv, rv);
                    return res;
                }
                BinaryOp::Mul => {
                    let _ = writeln!(self.out, "  {} = fmul {}{} {}, {}", res, fmf, ll_ty, lv, rv);
                    return res;
                }
                BinaryOp::Div => {
                    let _ = writeln!(self.out, "  {} = fdiv {}{} {}, {}", res, fmf, ll_ty, lv, rv);
                    return res;
                }
                BinaryOp::Rem => {
                    let _ = writeln!(self.out, "  {} = frem {} {}, {}", res, ll_ty, lv, rv);
                    return res;
                }
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    let pred = match op {
                        BinaryOp::Eq => "oeq",
                        BinaryOp::Ne => "one",
                        BinaryOp::Lt => "olt",
                        BinaryOp::Le => "ole",
                        BinaryOp::Gt => "ogt",
                        BinaryOp::Ge => "oge",
                        _ => unreachable!(),
                    };
                    let cmp = self.fresh();
                    let _ = writeln!(self.out, "  {} = fcmp {} {} {}, {}", cmp, pred, ll_ty, lv, rv);
                    let _ = writeln!(self.out, "  {} = zext i1 {} to i8", res, cmp);
                    return res;
                }
                _ => {}
            }
        }

        let is_unsigned =
            ty.is_unsigned() || matches!(ty, Type::Simd { elem, .. } if elem.is_unsigned());
        if self.overflow_checks && ty.is_integer() {
            match op {
                BinaryOp::Add => {
                    return self.emit_checked_int_op(
                        if is_unsigned { "uadd" } else { "sadd" },
                        ty,
                        lv,
                        rv,
                    );
                }
                BinaryOp::Sub => {
                    return self.emit_checked_int_op(
                        if is_unsigned { "usub" } else { "ssub" },
                        ty,
                        lv,
                        rv,
                    );
                }
                BinaryOp::Mul => {
                    return self.emit_checked_int_op(
                        if is_unsigned { "umul" } else { "smul" },
                        ty,
                        lv,
                        rv,
                    );
                }
                _ => {}
            }
        }
        match op {
            BinaryOp::Add => {
                let _ = writeln!(self.out, "  {} = add {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::Sub => {
                let _ = writeln!(self.out, "  {} = sub {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::Mul => {
                let _ = writeln!(self.out, "  {} = mul {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::Div => {
                let instr = if is_unsigned { "udiv" } else { "sdiv" };
                let _ = writeln!(self.out, "  {} = {} {} {}, {}", res, instr, ll_ty, lv, rv);
            }
            BinaryOp::Rem => {
                let instr = if is_unsigned { "urem" } else { "srem" };
                let _ = writeln!(self.out, "  {} = {} {} {}, {}", res, instr, ll_ty, lv, rv);
            }
            BinaryOp::BitAnd | BinaryOp::And => {
                let _ = writeln!(self.out, "  {} = and {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::BitOr | BinaryOp::Or => {
                let _ = writeln!(self.out, "  {} = or {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::BitXor => {
                let _ = writeln!(self.out, "  {} = xor {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::Shl => {
                let _ = writeln!(self.out, "  {} = shl {} {}, {}", res, ll_ty, lv, rv);
            }
            BinaryOp::Shr => {
                let instr = if is_unsigned { "lshr" } else { "ashr" };
                let _ = writeln!(self.out, "  {} = {} {} {}, {}", res, instr, ll_ty, lv, rv);
            }
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge => {
                let pred = match (op, is_unsigned) {
                    (BinaryOp::Eq, _) => "eq",
                    (BinaryOp::Ne, _) => "ne",
                    (BinaryOp::Lt, true) => "ult",
                    (BinaryOp::Le, true) => "ule",
                    (BinaryOp::Gt, true) => "ugt",
                    (BinaryOp::Ge, true) => "uge",
                    (BinaryOp::Lt, false) => "slt",
                    (BinaryOp::Le, false) => "sle",
                    (BinaryOp::Gt, false) => "sgt",
                    (BinaryOp::Ge, false) => "sge",
                    _ => unreachable!(),
                };
                let cmp = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp {} {} {}, {}",
                    cmp, pred, ll_ty, lv, rv
                );
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", res, cmp);
            }
        }
        res
    }

    fn emit_cast(&mut self, val: &str, src: &Type, dst: &Type) -> String {
        if src == dst {
            return val.to_string();
        }
        let s_ll = llvm_type(src);
        let d_ll = llvm_type(dst);
        if src.is_float() && dst.is_float() {
            let r = self.fresh();
            let op = if *src == Type::F32 { "fpext" } else { "fptrunc" };
            let _ = writeln!(self.out, "  {} = {} {} {} to {}", r, op, s_ll, val, d_ll);
            return r;
        }
        if src.is_integer() && dst.is_float() {
            let r = self.fresh();
            let op = if src.is_unsigned() { "uitofp" } else { "sitofp" };
            let _ = writeln!(self.out, "  {} = {} {} {} to {}", r, op, s_ll, val, d_ll);
            return r;
        }
        if src.is_float() && dst.is_integer() {
            let r = self.fresh();
            let op = if dst.is_unsigned() { "fptoui" } else { "fptosi" };
            let _ = writeln!(self.out, "  {} = {} {} {} to {}", r, op, s_ll, val, d_ll);
            return r;
        }
        if *src == Type::Bool && dst.is_integer() {
            if bit_width(dst) == 8 {
                return val.to_string();
            }
            let r = self.fresh();
            let _ = writeln!(self.out, "  {} = zext i8 {} to {}", r, val, d_ll);
            return r;
        }
        if src.is_integer() && *dst == Type::Bool {
            let cmp = self.fresh();
            let r = self.fresh();
            let _ = writeln!(self.out, "  {} = icmp ne {} {}, 0", cmp, s_ll, val);
            let _ = writeln!(self.out, "  {} = zext i1 {} to i8", r, cmp);
            return r;
        }
        if src.is_integer() && dst.is_integer() {
            let sw = bit_width(src);
            let dw = bit_width(dst);
            if sw == dw {
                return val.to_string();
            }
            let r = self.fresh();
            let op = if dw < sw {
                "trunc"
            } else if src.is_unsigned() {
                "zext"
            } else {
                "sext"
            };
            let _ = writeln!(self.out, "  {} = {} {} {} to {}", r, op, s_ll, val, d_ll);
            return r;
        }
        val.to_string()
    }

    fn emit_place_ptr(&mut self, place: &Place) -> (String, Type) {
        match place {
            Place::Local(lid) => (format!("%_l{}", lid), self.func.locals[*lid].ty.clone()),
            Place::Static(name) => (format!("@ichor_static_{}", name), Type::I64),
            Place::Deref(lid) => {
                let ptr_ty = self.func.locals[*lid].ty.clone();
                let inner_ty = match ptr_ty {
                    Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                        *inner
                    }
                    other => other,
                };
                let p = self.fresh();
                let _ = writeln!(self.out, "  {} = load ptr, ptr %_l{}, align 8", p, lid);
                (p, inner_ty)
            }
            Place::Field {
                base,
                struct_name,
                field,
                through_ptr,
            } => {
                let (mut base_ptr, _) = self.emit_place_ptr(base);
                if *through_ptr {
                    let deref = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = load ptr, ptr {}, align 8",
                        deref, base_ptr
                    );
                    base_ptr = deref;
                }
                let sl = &self.mir.layouts[struct_name];
                let (idx, fl) = sl
                    .fields
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.name == *field)
                    .expect("struct field exists");
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds %struct.{}, ptr {}, i32 0, i32 {}",
                    gep, struct_name, base_ptr, idx
                );
                (gep, fl.ty.clone())
            }
            Place::Index {
                base,
                index,
                through_ptr,
                array_len,
            } => {
                let (mut base_ptr, base_ty) = self.emit_place_ptr(base);
                if *through_ptr {
                    let deref = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = load ptr, ptr {}, align 8",
                        deref, base_ptr
                    );
                    base_ptr = deref;
                }
                let arr_ty = match base_ty {
                    Type::Ref { inner, .. } | Type::Box(inner) => *inner,
                    other => other,
                };
                let (elem_ty, len) = match arr_ty {
                    Type::Array { elem, len } => (*elem, len.max(1)),
                    other => (other, array_len.unwrap_or(1).max(1)),
                };
                let idx_val = self.emit_offset_as_i64(index);
                let arr_ll = format!("[{} x {}]", len, llvm_type(&elem_ty));
                let gep = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds {}, ptr {}, i64 0, i64 {}",
                    gep, arr_ll, base_ptr, idx_val
                );
                (gep, elem_ty)
            }
        }
    }

    fn emit_aggregate_ptr(&mut self, op: &Operand) -> (String, Type) {
        match op {
            Operand::Copy(p) => self.emit_place_ptr(p),
            Operand::Move(lid) => (format!("%_l{}", lid), self.func.locals[*lid].ty.clone()),
            _ => panic!("expected aggregate operand"),
        }
    }

    /// Loads either a scalar or a `Simd<T, N>` value into an SSA register.
    fn emit_value_operand(&mut self, op: &Operand) -> (String, Type) {
        self.emit_scalar_operand(op)
    }

    fn place_align(&self, place: &Place, ty: &Type) -> usize {
        match place {
            Place::Field {
                base, struct_name, ..
            } => {
                if self
                    .mir
                    .layouts
                    .get(struct_name)
                    .map(|sl| sl.repr == ichor_ast::ReprKind::Packed)
                    .unwrap_or(false)
                {
                    1
                } else {
                    self.place_align(base, ty)
                }
            }
            _ => self.layout(ty).align,
        }
    }

    fn emit_scalar_operand(&mut self, op: &Operand) -> (String, Type) {
        match op {
            Operand::ConstInt(v, ty) => {
                let s = match ty {
                    Type::U64 => format!("{}", *v as u64),
                    Type::U32 => format!("{}", *v as u32),
                    Type::U16 => format!("{}", *v as u16),
                    Type::U8 => format!("{}", *v as u8),
                    Type::I32 => format!("{}", *v as i32),
                    Type::I16 => format!("{}", *v as i16),
                    Type::I8 => format!("{}", *v as i8),
                    _ => format!("{}", v),
                };
                (s, ty.clone())
            }
            Operand::ConstFloat(f, ty) => (format_llvm_float(*f, ty), ty.clone()),
            Operand::ConstBool(b) => ((if *b { "1" } else { "0" }).to_string(), Type::Bool),
            Operand::ConstCStr(_) => (
                "null".to_string(),
                Type::RawPtr {
                    mutable: false,
                    inner: Box::new(Type::U8),
                },
            ),
            Operand::Unit | Operand::ConstStr(_) | Operand::FnAddr(_) => {
                ("0".to_string(), Type::Unit)
            }
            Operand::Copy(place) => {
                let (ptr, ty) = self.emit_place_ptr(place);
                let align = self.place_align(place, &ty);
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = load {}, ptr {}, align {}",
                    r,
                    llvm_type(&ty),
                    ptr,
                    align
                );
                (r, ty)
            }
            Operand::Move(lid) => {
                let ty = self.func.locals[*lid].ty.clone();
                let l = self.layout(&ty);
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = load {}, ptr %_l{}, align {}",
                    r,
                    llvm_type(&ty),
                    lid,
                    l.align
                );
                (r, ty)
            }
        }
    }
}

/// Compiles Ichor MIR to a native x86_64 executable by emitting textual LLVM 18 IR
/// and invoking the host `clang` driver with static target-cpu / target-feature flags,
/// optional ThinLTO, and optional PGO flags.
pub fn compile_via_llvm(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    lto: LtoMode,
    pgo: &PgoMode,
    target: &TargetConfig,
    resolved_linker: &crate::linker::ResolvedLinker,
) -> Result<(u128, u128), Diagnostic> {
    let codegen_start = std::time::Instant::now();
    let ll_ir = generate_llvm_ir_with_options(mir, target, overflow_checks);
    let tmp_ll = output_path.with_extension("ichor.ll");
    let tmp_o = output_path.with_extension("ichor.o");
    std::fs::write(&tmp_ll, &ll_ir).map_err(|e| {
        Diagnostic::error(
            "E0410",
            format!("failed to write temporary LLVM IR file: {}", e),
            Span::dummy(),
        )
    })?;

    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let has_multiversion = mir.functions.iter().any(|f| f.multiversion.is_some());

    let mut compile_cmd = Command::new("clang");
    compile_cmd.arg("-Wno-override-module").arg(opt_flag);

    // Static target-cpu selection
    if let Some(cpu) = &target.target_cpu {
        compile_cmd.arg(format!("-march={}", cpu));
    } else if opt_level >= 3 && !has_multiversion && target.target_features.is_empty() {
        compile_cmd.arg("-march=native");
    }

    // Static target-feature flags
    for raw in &target.target_features {
        match parse_target_feature(raw) {
            Ok((enabled, _, clang_name)) => {
                if enabled {
                    compile_cmd.arg(format!("-m{}", clang_name));
                } else {
                    compile_cmd.arg(format!("-mno-{}", clang_name));
                }
            }
            Err(msg) => {
                let _ = std::fs::remove_file(&tmp_ll);
                return Err(Diagnostic::error("E0413", msg, Span::dummy()));
            }
        }
    }

    // Deterministic floating-point by default; only enable FP contraction on explicit opt-in
    if target.fast_math {
        compile_cmd.arg("-ffp-contract=fast");
    } else {
        compile_cmd.arg("-ffp-contract=off");
    }

    if lto == LtoMode::Thin {
        compile_cmd.arg("-flto=thin");
    }

    match pgo {
        PgoMode::None => {}
        PgoMode::Generate(dir) => {
            compile_cmd.arg(format!("-fprofile-generate={}", dir.display()));
        }
        PgoMode::Use(path) => {
            compile_cmd.arg(format!("-fprofile-use={}", path.display()));
        }
    }

    let compile_status = compile_cmd.arg("-c").arg("-o").arg(&tmp_o).arg(&tmp_ll).output();
    let _ = std::fs::remove_file(&tmp_ll);
    let codegen_us = codegen_start.elapsed().as_micros();

    match compile_status {
        Ok(out) if out.status.success() => {}
        Ok(out) => {
            let _ = std::fs::remove_file(&tmp_o);
            return Err(Diagnostic::error(
                "E0411",
                format!(
                    "LLVM backend compilation failed (clang): {}",
                    String::from_utf8_lossy(&out.stderr)
                ),
                Span::dummy(),
            ));
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_o);
            return Err(Diagnostic::error(
                "E0412",
                format!("failed to invoke `clang` for LLVM IR backend: {}", e),
                Span::dummy(),
            ));
        }
    }

    let link_start = std::time::Instant::now();
    let link_driver = if lto == LtoMode::None && !matches!(pgo, PgoMode::Generate(_)) {
        crate::linker::find_link_driver(resolved_linker)
    } else {
        "clang"
    };
    let link_args =
        resolved_linker.build_driver_link_args(link_driver, crate::linker::default_link_threads());
    let mut link_cmd = Command::new(link_driver);
    if lto == LtoMode::Thin {
        link_cmd.arg("-flto=thin");
    }
    if let PgoMode::Generate(dir) = pgo {
        link_cmd.arg(format!("-fprofile-generate={}", dir.display()));
    }
    for arg in &link_args {
        link_cmd.arg(arg);
    }
    let link_status = link_cmd
        .arg(&tmp_o)
        .arg("-lm")
        .arg("-o")
        .arg(output_path)
        .output();
    let link_us = link_start.elapsed().as_micros();
    let _ = std::fs::remove_file(&tmp_o);

    match link_status {
        Ok(out) if out.status.success() => Ok((codegen_us, link_us)),
        Ok(out) => Err(Diagnostic::error(
            "E0411",
            format!(
                "LLVM backend linking failed ({} with {}): {}",
                link_driver,
                resolved_linker.display_name,
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0412",
            format!(
                "failed to invoke `{}` for LLVM IR linking: {}",
                link_driver, e
            ),
            Span::dummy(),
        )),
    }
}
