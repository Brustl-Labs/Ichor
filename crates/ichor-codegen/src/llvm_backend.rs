use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

use crate::{parse_target_feature, LtoMode, PgoMode, TargetConfig};

/// Returns the LLVM `target triple` string for `(arch, os)`.
pub fn llvm_target_triple_for(arch: &str, os: &str) -> String {
    crate::target_triple_for(arch, os)
}

/// Returns the LLVM `target datalayout` string for `(arch, os)`.
pub fn llvm_target_datalayout_for(arch: &str, os: &str) -> &'static str {
    match (
        crate::TargetArch::from_arch(arch),
        crate::linker::TargetPlatform::from_os(os),
    ) {
        (crate::TargetArch::X86_64, crate::linker::TargetPlatform::MacOs) => {
            "e-m:o-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128"
        }
        (crate::TargetArch::Aarch64, crate::linker::TargetPlatform::MacOs) => {
            "e-m:o-i64:64-i128:128-n32:64-S128"
        }
        (crate::TargetArch::Aarch64, crate::linker::TargetPlatform::Linux) => {
            "e-m:e-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128"
        }
        (crate::TargetArch::Aarch64, _) => "e-m:e-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128",
        _ => "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128",
    }
}

/// Emits valid textual LLVM IR targeting an explicit `(arch, os)` pair.
pub fn generate_llvm_ir_for_target(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
    arch: &str,
    os: &str,
) -> String {
    let all_indices: Vec<usize> = (0..mir.functions.len()).collect();
    generate_llvm_ir_for_cgu_target(mir, target, overflow_checks, 0, 1, &all_indices, arch, os)
}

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
    let all_indices: Vec<usize> = (0..mir.functions.len()).collect();
    generate_llvm_ir_for_cgu(mir, target, overflow_checks, 0, 1, &all_indices)
}

/// Generates independent textual LLVM 18 IR modules for each CGU in parallel using
/// `std::thread::scope`. Falls back to a single module when `mir.functions` is below the
/// multi-CGU threshold (unless overridden via `codegen_units`).
pub fn generate_llvm_ir_cgus(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
    codegen_units: Option<usize>,
) -> Vec<String> {
    let partitions = crate::cgu::partition_functions_contiguous(&mir.functions, codegen_units);
    let total_cgus = partitions.len();
    if total_cgus <= 1 {
        let all_indices: Vec<usize> = (0..mir.functions.len()).collect();
        return vec![generate_llvm_ir_for_cgu_target_with_exports(
            mir,
            target,
            overflow_checks,
            0,
            1,
            &all_indices,
            std::env::consts::ARCH,
            std::env::consts::OS,
            None,
        )];
    }

    // Compute cross-CGU exported function names so CGU-private `@ichor_fn_*` can use `internal`
    // linkage, allowing LLVM `-O3` to dead-strip inlined helpers and optimize interprocedurally.
    let fn_sigs: HashMap<String, (&[LocalId], &Type, Vec<Type>)> = mir
        .functions
        .iter()
        .map(|f| {
            let ptypes = f.params.iter().map(|&pid| f.locals[pid].ty.clone()).collect();
            (f.name.clone(), (f.params.as_slice(), &f.return_type, ptypes))
        })
        .collect();
    let mut fn_cgu: HashMap<&str, usize> = HashMap::with_capacity(mir.functions.len());
    for (cgu_idx, fn_indices) in partitions.iter().enumerate() {
        for &fi in fn_indices {
            fn_cgu.insert(mir.functions[fi].name.as_str(), cgu_idx);
        }
    }
    let mut cross_cgu_exported: BTreeSet<String> = BTreeSet::new();
    for (cgu_idx, fn_indices) in partitions.iter().enumerate() {
        let mut refs: BTreeSet<String> = BTreeSet::new();
        for &fi in fn_indices {
            collect_referenced_user_fns(&mir.functions[fi], &fn_sigs, &mut refs);
        }
        for r in refs {
            if fn_cgu.get(r.as_str()).copied() != Some(cgu_idx) {
                cross_cgu_exported.insert(r);
            }
        }
    }
    if fn_cgu.get("main").copied().is_some_and(|c| c != 0) {
        cross_cgu_exported.insert("main".to_string());
    }
    let cross_cgu_exported_ref = &cross_cgu_exported;

    std::thread::scope(|s| {
        let handles: Vec<_> = partitions
            .iter()
            .enumerate()
            .map(|(cgu_idx, fn_indices)| {
                s.spawn(move || {
                    generate_llvm_ir_for_cgu_target_with_exports(
                        mir,
                        target,
                        overflow_checks,
                        cgu_idx,
                        total_cgus,
                        fn_indices,
                        std::env::consts::ARCH,
                        std::env::consts::OS,
                        Some(cross_cgu_exported_ref),
                    )
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("LLVM IR CGU thread panicked"))
            .collect()
    })
}

fn collect_operand_fn_refs(
    op: &Operand,
    fn_sigs: &HashMap<String, (&[LocalId], &Type, Vec<Type>)>,
    refs: &mut BTreeSet<String>,
) {
    match op {
        Operand::FnAddr(name) => {
            if fn_sigs.contains_key(name) {
                refs.insert(name.clone());
            }
        }
        Operand::Copy(place) => collect_place_fn_refs(place, fn_sigs, refs),
        _ => {}
    }
}

fn collect_place_fn_refs(
    place: &Place,
    fn_sigs: &HashMap<String, (&[LocalId], &Type, Vec<Type>)>,
    refs: &mut BTreeSet<String>,
) {
    match place {
        Place::Field { base, .. } => collect_place_fn_refs(base, fn_sigs, refs),
        Place::Index { base, index, .. } => {
            collect_place_fn_refs(base, fn_sigs, refs);
            collect_operand_fn_refs(index, fn_sigs, refs);
        }
        _ => {}
    }
}

fn collect_rvalue_fn_refs(
    rval: &Rvalue,
    fn_sigs: &HashMap<String, (&[LocalId], &Type, Vec<Type>)>,
    refs: &mut BTreeSet<String>,
) {
    match rval {
        Rvalue::Use(op) | Rvalue::Unary(_, op) | Rvalue::Cast(op, _) => {
            collect_operand_fn_refs(op, fn_sigs, refs);
        }
        Rvalue::Binary(_, l, r) => {
            collect_operand_fn_refs(l, fn_sigs, refs);
            collect_operand_fn_refs(r, fn_sigs, refs);
        }
        Rvalue::Ref { place, .. } => collect_place_fn_refs(place, fn_sigs, refs),
        Rvalue::BoxNew { value, .. } | Rvalue::ArrayRepeat { value, .. } => {
            collect_operand_fn_refs(value, fn_sigs, refs);
        }
        Rvalue::StructInit { fields, .. } => {
            for (_, op) in fields {
                collect_operand_fn_refs(op, fn_sigs, refs);
            }
        }
        Rvalue::ArrayInit { elems, .. } => {
            for op in elems {
                collect_operand_fn_refs(op, fn_sigs, refs);
            }
        }
        Rvalue::SimdOp(_) => {}
    }
}

fn is_inline_lowered_builtin(callee: &str) -> bool {
    matches!(
        callee,
        "buf_read_i64"
            | "buf_read_u64"
            | "buf_write_i64"
            | "buf_write_u64"
            | "buf_read_u8"
            | "buf_write_u8"
            | "buf_as_slice"
            | "buf_as_slice_mut"
            | "buf_as_slice_u8"
            | "buf_as_slice_u8_mut"
            | "buf_read"
            | "buf_write"
            | "buf_ref"
            | "buf_ref_mut"
            | "buf_copy_bytes"
            | "buf_zero_bytes"
            | "wrapping_add_u64"
            | "wrapping_sub_u64"
            | "wrapping_mul_u64"
            | "wrapping_add"
            | "wrapping_sub"
            | "wrapping_mul"
            | "hash_map_ctz16"
    )
}

fn collect_referenced_user_fns(
    func: &MirFunction,
    fn_sigs: &HashMap<String, (&[LocalId], &Type, Vec<Type>)>,
    refs: &mut BTreeSet<String>,
) {
    for bb in &func.blocks {
        for stmt in &bb.stmts {
            match stmt {
                MirStmt::Assign(place, rval) => {
                    collect_place_fn_refs(place, fn_sigs, refs);
                    collect_rvalue_fn_refs(rval, fn_sigs, refs);
                }
                MirStmt::Call { callee, args, .. } => {
                    if let Some(target_fn) = callee.strip_prefix("__ichor_fn_addr_") {
                        if fn_sigs.contains_key(target_fn) {
                            refs.insert(target_fn.to_string());
                        }
                    } else if let Some(wname) = callee
                        .strip_prefix("sync_scope_spawn_async::")
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_async::"))
                    {
                        let poll_name = format!("__poll_{}", wname);
                        if fn_sigs.contains_key(&poll_name) {
                            refs.insert(poll_name);
                        }
                    } else if let Some(wname) = callee
                        .strip_prefix("sync_scope_spawn_typed::")
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"))
                    {
                        if fn_sigs.contains_key(wname) {
                            refs.insert(wname.to_string());
                        }
                    } else if !is_inline_lowered_builtin(callee) && fn_sigs.contains_key(callee) {
                        refs.insert(callee.clone());
                    }
                    for arg in args {
                        collect_operand_fn_refs(arg, fn_sigs, refs);
                    }
                }
                MirStmt::CallIndirect { callee, args, .. } => {
                    collect_operand_fn_refs(callee, fn_sigs, refs);
                    for arg in args {
                        collect_operand_fn_refs(arg, fn_sigs, refs);
                    }
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    ..
                } => {
                    collect_operand_fn_refs(base_ptr, fn_sigs, refs);
                    collect_operand_fn_refs(offset, fn_sigs, refs);
                    if let Some(m) = mask {
                        collect_operand_fn_refs(m, fn_sigs, refs);
                    }
                    collect_operand_fn_refs(value, fn_sigs, refs);
                }
                MirStmt::BoundsCheck { index, .. } => {
                    collect_operand_fn_refs(index, fn_sigs, refs);
                }
                MirStmt::Drop { place, .. } => {
                    collect_place_fn_refs(place, fn_sigs, refs);
                }
            }
        }
        match &bb.terminator {
            Terminator::Branch { cond, .. } => collect_operand_fn_refs(cond, fn_sigs, refs),
            Terminator::Return(Some(op)) => collect_operand_fn_refs(op, fn_sigs, refs),
            _ => {}
        }
    }
}

fn format_user_fn_declare(mir: &MirProgram, func: &MirFunction, sym_name: &str) -> String {
    let ret_is_agg = is_aggregate(&func.return_type);
    let ret_str = if func.return_type == Type::Unit || ret_is_agg {
        "void".to_string()
    } else {
        format!("noundef {}", llvm_type(&func.return_type))
    };

    let mut param_parts = Vec::new();
    if ret_is_agg {
        let l = layout_of(&func.return_type, &mir.layouts);
        param_parts.push(format!(
            "ptr noalias noundef nonnull align {} dereferenceable({})",
            l.align,
            l.size.max(1)
        ));
    }

    for &pid in &func.params {
        let decl = &func.locals[pid];
        if is_aggregate(&decl.ty) {
            let l = layout_of(&decl.ty, &mir.layouts);
            param_parts.push(format!(
                "ptr noundef nonnull readonly align {} dereferenceable({})",
                l.align,
                l.size.max(1)
            ));
        } else {
            match &decl.ty {
                Type::Ref { mutable, inner } => {
                    let inner_l = layout_of(inner, &mir.layouts);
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
                        " align {} dereferenceable({})",
                        inner_l.align, deref_bytes
                    );
                    param_parts.push(attrs);
                }
                Type::Box(inner) => {
                    let inner_l = layout_of(inner, &mir.layouts);
                    let deref_bytes = decl
                        .alias
                        .dereferenceable_bytes
                        .unwrap_or(inner_l.size)
                        .max(1);
                    param_parts.push(format!(
                        "ptr noalias noundef nonnull align {} dereferenceable({})",
                        inner_l.align, deref_bytes
                    ));
                }
                _ => {
                    param_parts.push(format!("{} noundef", llvm_type(&decl.ty)));
                }
            }
        }
    }

    format!("declare {} @{}({})", ret_str, sym_name, param_parts.join(", "))
}

fn generate_llvm_ir_for_cgu(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
    cgu_idx: usize,
    total_cgus: usize,
    fn_indices: &[usize],
) -> String {
    generate_llvm_ir_for_cgu_target(
        mir,
        target,
        overflow_checks,
        cgu_idx,
        total_cgus,
        fn_indices,
        std::env::consts::ARCH,
        std::env::consts::OS,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_llvm_ir_for_cgu_target(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
    cgu_idx: usize,
    total_cgus: usize,
    fn_indices: &[usize],
    arch: &str,
    os: &str,
) -> String {
    generate_llvm_ir_for_cgu_target_with_exports(
        mir,
        target,
        overflow_checks,
        cgu_idx,
        total_cgus,
        fn_indices,
        arch,
        os,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn generate_llvm_ir_for_cgu_target_with_exports(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
    cgu_idx: usize,
    total_cgus: usize,
    fn_indices: &[usize],
    arch: &str,
    os: &str,
    cross_cgu_exported: Option<&BTreeSet<String>>,
) -> String {
    let is_x86_64 = crate::TargetArch::from_arch(arch) == crate::TargetArch::X86_64;
    let is_multi_cgu = total_cgus > 1;
    let is_primary_cgu = cgu_idx == 0;
    let has_main = mir.functions.iter().any(|f| f.name == "main");

    let mut out = String::with_capacity(if is_multi_cgu { 8192 } else { 24576 });
    let mut fn_buf = String::with_capacity(if is_multi_cgu { 8192 } else { 16384 });
    let mut intrinsics: BTreeSet<String> = BTreeSet::new();
    let mut used_helpers: BTreeSet<&'static str> = BTreeSet::new();
    let mut str_globals: Vec<String> = Vec::new();
    let mut next_str_id: usize = 0;

    let needs_sys = crate::c_backend::program_uses_sys_intrinsics(mir);
    let needs_rt = crate::c_backend::program_uses_rt_bridge(mir) || needs_sys;

    let has_multiversion = mir.functions.iter().any(|f| f.multiversion.is_some());
    let has_cpu_feature_query = mir.functions.iter().any(|f| {
        f.blocks.iter().any(|bb| {
            bb.stmts.iter().any(|s| {
                matches!(
                    s,
                    MirStmt::Assign(_, Rvalue::SimdOp(sop)) if matches!(sop.as_ref(), SimdOp::CpuFeature(_))
                )
            })
        })
    });
    let need_cpu_init = has_multiversion || has_cpu_feature_query;

    let cgu_functions: Vec<&MirFunction> = fn_indices.iter().map(|&i| &mir.functions[i]).collect();
    let local_fn_names: HashSet<&str> = cgu_functions.iter().map(|f| f.name.as_str()).collect();
    let cgu_has_multiversion = cgu_functions.iter().any(|f| f.multiversion.is_some());

    if is_multi_cgu {
        let _ = writeln!(out, "; ModuleID = 'ichor_module_cgu_{}'", cgu_idx);
    } else {
        let _ = writeln!(out, "; ModuleID = 'ichor_module'");
    }
    let _ = writeln!(
        out,
        "target datalayout = \"{}\"",
        llvm_target_datalayout_for(arch, os)
    );
    let _ = writeln!(
        out,
        "target triple = \"{}\"\n",
        llvm_target_triple_for(arch, os)
    );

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
    out.push_str("declare i32 @snprintf(ptr noundef, i64 noundef, ptr noundef, ...)\n");
    out.push_str("declare i64 @write(i32 noundef, ptr noundef, i64 noundef)\n");
    out.push_str("declare void @exit(i32 noundef) noreturn\n");
    out.push_str("declare noalias ptr @malloc(i64 noundef)\n");
    out.push_str("declare ptr @realloc(ptr noundef, i64 noundef)\n");
    out.push_str("declare void @free(ptr noundef)\n");
    out.push_str("declare ptr @getenv(ptr noundef)\n");
    out.push_str("declare i32 @memcmp(ptr noundef, ptr noundef, i64 noundef)\n");
    out.push_str("declare void @llvm.memcpy.p0.p0.i64(ptr noalias nocapture writeonly, ptr noalias nocapture readonly, i64, i1 immarg)\n");
    out.push_str("declare void @llvm.trap()\n\n");

    let mut declared_externs: HashSet<String> = [
        "printf", "snprintf", "write", "exit", "malloc", "realloc", "free", "getenv", "memcmp",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    // External FFI function declarations (`mir.extern_fns`)
    for ef in &mir.extern_fns {
        if declared_externs.insert(ef.name.clone()) {
            let ret = llvm_c_abi_ret(&ef.return_type);
            let params: Vec<String> = ef.params.iter().map(llvm_c_abi_param).collect();
            let _ = writeln!(out, "declare {} @{}({})", ret, ef.name, params.join(", "));
        }
    }
    if !mir.extern_fns.is_empty() {
        out.push('\n');
    }

    // Module-level static definitions (`mir.statics`)
    for st in &mir.statics {
        let ll_ty = llvm_type(&st.ty);
        let align = layout_of(&st.ty, &mir.layouts).align;
        if is_multi_cgu {
            if is_primary_cgu {
                let kind = if st.mutable { "global" } else { "constant" };
                let init = format_static_init(st);
                let _ = writeln!(
                    out,
                    "@ichor_static_{} = {} {} {}, align {}",
                    st.name, kind, ll_ty, init, align
                );
            } else {
                let kind = if st.mutable {
                    "external global"
                } else {
                    "external constant"
                };
                let _ = writeln!(
                    out,
                    "@ichor_static_{} = {} {}, align {}",
                    st.name, kind, ll_ty, align
                );
            }
        } else {
            let linkage = if st.mutable {
                "internal global"
            } else {
                "internal constant"
            };
            let init = format_static_init(st);
            let _ = writeln!(
                out,
                "@ichor_static_{} = {} {} {}, align {}",
                st.name, linkage, ll_ty, init, align
            );
        }
    }
    if !mir.statics.is_empty() {
        out.push('\n');
    }

    if need_cpu_init {
        if is_primary_cgu {
            out.push_str(
                "@.env_disable_avx2 = private unnamed_addr constant [19 x i8] c\"ICHOR_DISABLE_AVX2\\00\", align 1\n",
            );
            out.push_str(
                "@.env_cpu_features = private unnamed_addr constant [19 x i8] c\"ICHOR_CPU_FEATURES\\00\", align 1\n",
            );
            let global_vis = if is_multi_cgu { "global" } else { "internal global" };
            let _ = writeln!(out, "@ichor_cpu_features = {} i32 0, align 4", global_vis);
            for func in &mir.functions {
                if func.multiversion.is_some() {
                    let _ = writeln!(
                        out,
                        "@ichor_mv_ptr_{} = {} ptr @ichor_fn_{}.baseline, align 8",
                        func.name, global_vis, func.name
                    );
                }
            }
            out.push_str(
                "@llvm.global_ctors = appending global [1 x { i32, ptr, ptr }] [{ i32, ptr, ptr } { i32 65535, ptr @ichor_init_cpu_features, ptr null }]\n",
            );
        } else {
            out.push_str("@ichor_cpu_features = external global i32, align 4\n");
            for func in &cgu_functions {
                if func.multiversion.is_some() {
                    let _ = writeln!(
                        out,
                        "@ichor_mv_ptr_{} = external global ptr, align 8",
                        func.name
                    );
                }
            }
        }
    }
    out.push('\n');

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
    let extern_sigs: HashMap<String, (&[Type], &Type)> = mir
        .extern_fns
        .iter()
        .map(|ef| (ef.name.clone(), (ef.params.as_slice(), &ef.return_type)))
        .collect();

    // Emit cross-CGU `declare` statements for user functions referenced across CGU boundaries.
    let mut available_externally_fns: Vec<&MirFunction> = Vec::new();
    if is_multi_cgu {
        let mut cross_cgu_refs: BTreeSet<String> = BTreeSet::new();
        for func in &cgu_functions {
            collect_referenced_user_fns(func, &fn_sigs, &mut cross_cgu_refs);
        }
        if is_primary_cgu && mir.functions.iter().any(|f| f.name == "main") {
            cross_cgu_refs.insert("main".to_string());
        }
        let fn_by_name: HashMap<&str, &MirFunction> = mir
            .functions
            .iter()
            .map(|f| (f.name.as_str(), f))
            .collect();
        let mut emitted_any_decl = false;
        for fname in &cross_cgu_refs {
            if !local_fn_names.contains(fname.as_str()) {
                if let Some(target_fn) = fn_by_name.get(fname.as_str()) {
                    let is_tiny_leaf = target_fn.name != "main"
                        && target_fn.multiversion.is_none()
                        && target_fn.blocks.len() <= 6
                        && target_fn
                            .blocks
                            .iter()
                            .map(|bb| bb.stmts.len())
                            .sum::<usize>()
                            <= 96
                        && {
                            let mut nested = BTreeSet::new();
                            collect_referenced_user_fns(target_fn, &fn_sigs, &mut nested);
                            nested.is_empty()
                        }
                        && !target_fn.blocks.iter().any(|bb| {
                            bb.stmts.iter().any(|s| {
                                matches!(
                                    s,
                                    MirStmt::Call { callee, .. }
                                        if callee.starts_with("sync_scope_spawn_typed::")
                                            || callee.starts_with("sync_detached_spawn_typed::")
                                )
                            })
                        });
                    const MAX_AVAILABLE_EXTERNALLY_PER_CGU: usize = 64;
                    if is_tiny_leaf && available_externally_fns.len() < MAX_AVAILABLE_EXTERNALLY_PER_CGU {
                        available_externally_fns.push(target_fn);
                    } else {
                        let decl = format_user_fn_declare(
                            mir,
                            target_fn,
                            &format!("ichor_fn_{}", target_fn.name),
                        );
                        let _ = writeln!(out, "{}", decl);
                        emitted_any_decl = true;
                    }
                }
            }
        }
        // In CGU 0, declare remote multiversion clones referenced by `@ichor_mv_ptr_*` and
        // `@ichor_init_cpu_features`.
        if is_primary_cgu && need_cpu_init {
            for func in &mir.functions {
                if let Some(targets) = &func.multiversion {
                    if !local_fn_names.contains(func.name.as_str()) {
                        let want_avx2 =
                            targets.iter().any(|t| matches!(t.as_str(), "avx2" | "fma" | "avx"));
                        let want_sse42 = targets.iter().any(|t| t == "sse4_2");
                        let _ = writeln!(
                            out,
                            "{}",
                            format_user_fn_declare(
                                mir,
                                func,
                                &format!("ichor_fn_{}.baseline", func.name)
                            )
                        );
                        if want_sse42 {
                            let _ = writeln!(
                                out,
                                "{}",
                                format_user_fn_declare(
                                    mir,
                                    func,
                                    &format!("ichor_fn_{}.sse4_2", func.name)
                                )
                            );
                        }
                        if want_avx2 {
                            let _ = writeln!(
                                out,
                                "{}",
                                format_user_fn_declare(
                                    mir,
                                    func,
                                    &format!("ichor_fn_{}.avx2", func.name)
                                )
                            );
                        }
                        emitted_any_decl = true;
                    }
                }
            }
        }
        if emitted_any_decl {
            out.push('\n');
        }
    }

    // Emit typed pthread trampolines for `spawn_scoped` and `spawn_detached` used in this CGU
    emit_typed_spawn_trampolines(&mut fn_buf, mir, &cgu_functions, &fn_sigs);

    // Attribute groups:
    // #0 = default function attributes (with optional static target-cpu/target-features)
    // #1 = baseline x86-64 (+sse2,-sse4.2,-avx,-avx2,-fma)
    // #2 = sse4_2 (+sse4.2,-avx,-avx2,-fma)
    // #3 = avx2 (+avx2,+fma,+bmi,+bmi2)
    let all_mv_functions: Vec<&MirFunction> = mir
        .functions
        .iter()
        .filter(|f| f.multiversion.is_some())
        .collect();

    for func in &cgu_functions {
        if let Some(targets) = &func.multiversion {
            let want_avx2 = targets.iter().any(|t| matches!(t.as_str(), "avx2" | "fma" | "avx"));
            let want_sse42 = targets.iter().any(|t| t == "sse4_2");
            // In multi-CGU mode, clones residing in CGU > 0 must have external visibility so
            // CGU 0's `@ichor_mv_ptr_*` initializer and `@ichor_init_cpu_features` can reference them.
            let clones_internal = !is_multi_cgu || is_primary_cgu;

            // Always emit baseline clone (#1) in the same CGU as its dispatcher
            {
                let mut emitter = FnEmitter {
                    out: &mut fn_buf,
                    mir,
                    func,
                    structs: &struct_map,
                    fn_sigs: &fn_sigs,
                    extern_sigs: &extern_sigs,
                    intrinsics: &mut intrinsics,
                    used_helpers: &mut used_helpers,
                    str_globals: &mut str_globals,
                    next_str_id: &mut next_str_id,
                    target,
                    overflow_checks,
                    next_reg: 0,
                    addr_taken: Vec::new(),
                    local_storage: Vec::new(),
                    ssa_vals: Vec::new(),
                };
                emitter.emit_function_named(
                    &format!("ichor_fn_{}.baseline", func.name),
                    "#1",
                    clones_internal,
                );
            }
            if want_sse42 {
                let mut emitter = FnEmitter {
                    out: &mut fn_buf,
                    mir,
                    func,
                    structs: &struct_map,
                    fn_sigs: &fn_sigs,
                    extern_sigs: &extern_sigs,
                    intrinsics: &mut intrinsics,
                    used_helpers: &mut used_helpers,
                    str_globals: &mut str_globals,
                    next_str_id: &mut next_str_id,
                    target,
                    overflow_checks,
                    next_reg: 0,
                    addr_taken: Vec::new(),
                    local_storage: Vec::new(),
                    ssa_vals: Vec::new(),
                };
                emitter.emit_function_named(
                    &format!("ichor_fn_{}.sse4_2", func.name),
                    "#2",
                    clones_internal,
                );
            }
            if want_avx2 {
                let mut emitter = FnEmitter {
                    out: &mut fn_buf,
                    mir,
                    func,
                    structs: &struct_map,
                    fn_sigs: &fn_sigs,
                    extern_sigs: &extern_sigs,
                    intrinsics: &mut intrinsics,
                    used_helpers: &mut used_helpers,
                    str_globals: &mut str_globals,
                    next_str_id: &mut next_str_id,
                    target,
                    overflow_checks,
                    next_reg: 0,
                    addr_taken: Vec::new(),
                    local_storage: Vec::new(),
                    ssa_vals: Vec::new(),
                };
                emitter.emit_function_named(
                    &format!("ichor_fn_{}.avx2", func.name),
                    "#3",
                    clones_internal,
                );
            }

            // Emit runtime dispatch wrapper @ichor_fn_<name>
            emit_multiversion_dispatcher(&mut fn_buf, mir, func, !is_multi_cgu);
        } else {
            let mut emitter = FnEmitter {
                out: &mut fn_buf,
                mir,
                func,
                structs: &struct_map,
                fn_sigs: &fn_sigs,
                extern_sigs: &extern_sigs,
                intrinsics: &mut intrinsics,
                used_helpers: &mut used_helpers,
                str_globals: &mut str_globals,
                next_str_id: &mut next_str_id,
                target,
                overflow_checks,
                next_reg: 0,
                addr_taken: Vec::new(),
                local_storage: Vec::new(),
                ssa_vals: Vec::new(),
            };
            let fn_is_internal = !is_multi_cgu
                || (has_main && cross_cgu_exported.is_some_and(|exp| !exp.contains(&func.name)));
            emitter.emit_function_named(&format!("ichor_fn_{}", func.name), "#0", fn_is_internal);
        }
    }

    for func in &available_externally_fns {
        let mut emitter = FnEmitter {
            out: &mut fn_buf,
            mir,
            func,
            structs: &struct_map,
            fn_sigs: &fn_sigs,
            extern_sigs: &extern_sigs,
            intrinsics: &mut intrinsics,
            used_helpers: &mut used_helpers,
            str_globals: &mut str_globals,
            next_str_id: &mut next_str_id,
            target,
            overflow_checks,
            next_reg: 0,
            addr_taken: Vec::new(),
            local_storage: Vec::new(),
            ssa_vals: Vec::new(),
        };
        emitter.emit_function_with_linkage(
            &format!("ichor_fn_{}", func.name),
            "#0",
            "available_externally ",
        );
    }

    if need_cpu_init && is_primary_cgu {
        emit_cpu_init_ctor(&mut fn_buf, &all_mv_functions, !is_multi_cgu, is_x86_64);
    }

    // Emit C main entry point calling @ichor_fn_main (only in CGU 0)
    if is_primary_cgu {
        if let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") {
            if needs_rt {
                fn_buf.push_str("define i32 @main(i32 %argc, ptr %argv) #0 {\nentry:\n");
                if !declared_externs.contains("ichor_rt_init_args") {
                    intrinsics.insert("declare void @ichor_rt_init_args(i32, ptr)".to_string());
                }
                fn_buf.push_str("  call void @ichor_rt_init_args(i32 %argc, ptr %argv)\n");
            } else {
                fn_buf.push_str("define i32 @main() #0 {\nentry:\n");
            }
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
    }

    // Insert dynamically required string literal globals
    for sg in &str_globals {
        out.push_str(sg);
        out.push('\n');
    }
    if !str_globals.is_empty() {
        out.push('\n');
    }

    // Insert dynamically required LLVM vector/math/runtime declarations
    for decl in &intrinsics {
        out.push_str(decl);
        out.push('\n');
    }
    if !intrinsics.is_empty() {
        out.push('\n');
    }
    // Emit only the built-in print/assert/panic format globals and helpers used by this CGU
    emit_print_helper_globals(&mut out, &used_helpers);
    emit_print_helpers(&mut out, &used_helpers);
    out.push_str(&fn_buf);

    // Emit attribute groups
    let default_attrs = build_default_fn_attrs(target);
    let _ = writeln!(out, "attributes #0 = {{ {} }}", default_attrs);
    if cgu_has_multiversion {
        if is_x86_64 {
            out.push_str(
                "attributes #1 = { nounwind noinline \"target-cpu\"=\"x86-64\" \"target-features\"=\"+sse2,-sse4.2,-avx,-avx2,-fma\" }\n",
            );
            out.push_str(
                "attributes #2 = { nounwind noinline \"target-cpu\"=\"x86-64\" \"target-features\"=\"+sse4.2,-avx,-avx2,-fma\" }\n",
            );
            out.push_str(
                "attributes #3 = { nounwind noinline \"target-cpu\"=\"x86-64\" \"target-features\"=\"+avx2,+fma,+bmi,+bmi2\" }\n",
            );
        } else {
            out.push_str("attributes #1 = { nounwind noinline }\n");
            out.push_str("attributes #2 = { nounwind noinline }\n");
            out.push_str("attributes #3 = { nounwind noinline }\n");
        }
    }
    out.push('\n');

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

fn emit_multiversion_dispatcher(
    out: &mut String,
    mir: &MirProgram,
    func: &MirFunction,
    is_internal: bool,
) {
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

    let linkage = if is_internal { "internal " } else { "" };
    let _ = writeln!(
        out,
        "define {}{} @ichor_fn_{}({}) #1 {{\nentry:",
        linkage,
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

fn emit_cpu_init_ctor(
    out: &mut String,
    mv_functions: &[&MirFunction],
    is_internal: bool,
    is_x86_64: bool,
) {
    // Bitmask layout in @ichor_cpu_features:
    // bit 0 (1):  sse4_2
    // bit 1 (2):  avx
    // bit 2 (4):  fma
    // bit 3 (8):  avx2
    // bit 4 (16): bmi1
    // bit 5 (32): bmi2
    let linkage = if is_internal { "internal " } else { "" };
    let _ = writeln!(out, "define {}void @ichor_init_cpu_features() nounwind {{", linkage);
    if !is_x86_64 {
        // Non-x86_64 targets (e.g. aarch64 Linux / Apple Silicon macOS) do not support x86
        // `cpuid` / `xgetbv` instructions; initialize x86 feature mask to 0 and dispatch
        // multiversioned functions cleanly to their portable baseline implementation.
        out.push_str("entry:\n  store i32 0, ptr @ichor_cpu_features, align 4\n");
        for func in mv_functions {
            let _ = writeln!(
                out,
                "  store ptr @ichor_fn_{}.baseline, ptr @ichor_mv_ptr_{}, align 8",
                func.name, func.name
            );
        }
        out.push_str("  ret void\n}\n\n");
        return;
    }
    out.push_str(
        "entry:\n\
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

fn emit_print_helper_globals(out: &mut String, used_helpers: &BTreeSet<&'static str>) {
    if used_helpers.is_empty() {
        return;
    }
    if used_helpers.contains("ichor_print_i64") {
        out.push_str("@.fmt_i64 = private unnamed_addr constant [5 x i8] c\"%lld\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_println_i64") {
        out.push_str("@.fmt_i64_ln = private unnamed_addr constant [6 x i8] c\"%lld\\0A\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_print_f64") || used_helpers.contains("ichor_print_f32") {
        out.push_str("@.fmt_f64 = private unnamed_addr constant [5 x i8] c\"%.6f\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_println_f64") || used_helpers.contains("ichor_println_f32") {
        out.push_str("@.fmt_f64_ln = private unnamed_addr constant [6 x i8] c\"%.6f\\0A\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_print_bool") {
        out.push_str("@.fmt_str = private unnamed_addr constant [3 x i8] c\"%s\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_println_bool") {
        out.push_str("@.fmt_str_ln = private unnamed_addr constant [4 x i8] c\"%s\\0A\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_print_str") {
        out.push_str("@.fmt_str_n = private unnamed_addr constant [5 x i8] c\"%.*s\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_println_str") {
        out.push_str("@.fmt_str_n_ln = private unnamed_addr constant [6 x i8] c\"%.*s\\0A\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_print_bool") || used_helpers.contains("ichor_println_bool") {
        out.push_str("@.str_true = private unnamed_addr constant [5 x i8] c\"true\\00\", align 1\n");
        out.push_str("@.str_false = private unnamed_addr constant [6 x i8] c\"false\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_assert") {
        out.push_str("@.msg_assert = private unnamed_addr constant [17 x i8] c\"assertion failed\\0A\", align 1\n");
    }
    if used_helpers.contains("ichor_assert_eq") {
        out.push_str("@.fmt_assert_eq = private unnamed_addr constant [32 x i8] c\"assertion failed: %lld != %lld\\0A\\00\", align 1\n");
    }
    if used_helpers.contains("ichor_panic") {
        out.push_str("@.msg_panic = private unnamed_addr constant [15 x i8] c\"explicit panic\\0A\", align 1\n");
    }
    if used_helpers.contains("ichor_rt_panic_str") {
        out.push_str("@.msg_panic_prefix = private unnamed_addr constant [7 x i8] c\"panic: \", align 1\n");
    }
    if used_helpers.contains("ichor_println_str") || used_helpers.contains("ichor_rt_panic_str") {
        out.push_str("@.msg_newline = private unnamed_addr constant [1 x i8] c\"\\0A\", align 1\n");
    }
    out.push('\n');
}

fn emit_print_helpers(out: &mut String, used_helpers: &BTreeSet<&'static str>) {
    if used_helpers.contains("ichor_print_i64") {
        out.push_str(
            "define internal void @ichor_print_i64(i64 noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_i64, i64 noundef %v)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_println_i64") {
        out.push_str(
            "define internal void @ichor_println_i64(i64 noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_i64_ln, i64 noundef %v)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_print_f64") {
        out.push_str(
            "define internal void @ichor_print_f64(double noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64, double noundef %v)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_println_f64") {
        out.push_str(
            "define internal void @ichor_println_f64(double noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64_ln, double noundef %v)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_print_f32") {
        out.push_str(
            "define internal void @ichor_print_f32(float noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20%d = fpext float %v to double\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64, double noundef %d)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_println_f32") {
        out.push_str(
            "define internal void @ichor_println_f32(float noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20%d = fpext float %v to double\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_f64_ln, double noundef %d)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_assert") {
        out.push_str(
            "define internal void @ichor_assert(i8 noundef %cond) nounwind {\n\
             entry:\n\
             \x20\x20%ok = icmp ne i8 %cond, 0\n\
             \x20\x20br i1 %ok, label %pass, label %fail\n\
             pass:\n\
             \x20\x20ret void\n\
             fail:\n\
             \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_assert, i64 noundef 17)\n\
             \x20\x20call void @exit(i32 noundef 101)\n\
             \x20\x20unreachable\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_assert_eq") {
        out.push_str(
            "define internal void @ichor_assert_eq(i64 noundef %a, i64 noundef %b) nounwind {\n\
             entry:\n\
             \x20\x20%ok = icmp eq i64 %a, %b\n\
             \x20\x20br i1 %ok, label %pass, label %fail\n\
             pass:\n\
             \x20\x20ret void\n\
             fail:\n\
             \x20\x20%buf = alloca [96 x i8], align 1\n\
             \x20\x20%n = call i32 (ptr, i64, ptr, ...) @snprintf(ptr noundef %buf, i64 noundef 96, ptr noundef @.fmt_assert_eq, i64 noundef %a, i64 noundef %b)\n\
             \x20\x20%n64 = sext i32 %n to i64\n\
             \x20\x20call i64 @write(i32 noundef 2, ptr noundef %buf, i64 noundef %n64)\n\
             \x20\x20call void @exit(i32 noundef 101)\n\
             \x20\x20unreachable\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_panic") {
        out.push_str(
            "define internal void @ichor_panic() nounwind {\n\
             entry:\n\
             \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_panic, i64 noundef 15)\n\
             \x20\x20call void @exit(i32 noundef 101)\n\
             \x20\x20unreachable\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_print_bool") {
        out.push_str(
            "define internal void @ichor_print_bool(i8 noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20%c = icmp ne i8 %v, 0\n\
             \x20\x20%s = select i1 %c, ptr @.str_true, ptr @.str_false\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str, ptr noundef %s)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_println_bool") {
        out.push_str(
            "define internal void @ichor_println_bool(i8 noundef %v) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20%c = icmp ne i8 %v, 0\n\
             \x20\x20%s = select i1 %c, ptr @.str_true, ptr @.str_false\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str_ln, ptr noundef %s)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_print_str") {
        out.push_str(
            "define internal void @ichor_print_str({ ptr, i64 } %s) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20%p = extractvalue { ptr, i64 } %s, 0\n\
             \x20\x20%len = extractvalue { ptr, i64 } %s, 1\n\
             \x20\x20%p_ok = icmp ne ptr %p, null\n\
             \x20\x20%len_ok = icmp sgt i64 %len, 0\n\
             \x20\x20%ok = and i1 %p_ok, %len_ok\n\
             \x20\x20br i1 %ok, label %do_print, label %done\n\
             do_print:\n\
             \x20\x20%len32 = trunc i64 %len to i32\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str_n, i32 noundef %len32, ptr noundef %p)\n\
             \x20\x20br label %done\n\
             done:\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_println_str") {
        out.push_str(
            "define internal void @ichor_println_str({ ptr, i64 } %s) nounwind inlinehint {\n\
             entry:\n\
             \x20\x20%p = extractvalue { ptr, i64 } %s, 0\n\
             \x20\x20%len = extractvalue { ptr, i64 } %s, 1\n\
             \x20\x20%p_ok = icmp ne ptr %p, null\n\
             \x20\x20%len_ok = icmp sgt i64 %len, 0\n\
             \x20\x20%ok = and i1 %p_ok, %len_ok\n\
             \x20\x20br i1 %ok, label %do_print, label %empty\n\
             do_print:\n\
             \x20\x20%len32 = trunc i64 %len to i32\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str_n_ln, i32 noundef %len32, ptr noundef %p)\n\
             \x20\x20ret void\n\
             empty:\n\
             \x20\x20call i32 (ptr, ...) @printf(ptr noundef @.fmt_str_n_ln, i32 noundef 0, ptr noundef @.msg_newline)\n\
             \x20\x20ret void\n\
             }\n\n",
        );
    }
    if used_helpers.contains("ichor_rt_panic_str") {
        out.push_str(
            "define internal void @ichor_rt_panic_str({ ptr, i64 } %s) nounwind {\n\
             entry:\n\
             \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_panic_prefix, i64 noundef 7)\n\
             \x20\x20%p = extractvalue { ptr, i64 } %s, 0\n\
             \x20\x20%len = extractvalue { ptr, i64 } %s, 1\n\
             \x20\x20%p_ok = icmp ne ptr %p, null\n\
             \x20\x20%len_ok = icmp sgt i64 %len, 0\n\
             \x20\x20%ok = and i1 %p_ok, %len_ok\n\
             \x20\x20br i1 %ok, label %do_write, label %finish\n\
             do_write:\n\
             \x20\x20call i64 @write(i32 noundef 2, ptr noundef %p, i64 noundef %len)\n\
             \x20\x20br label %finish\n\
             finish:\n\
             \x20\x20call i64 @write(i32 noundef 2, ptr noundef @.msg_newline, i64 noundef 1)\n\
             \x20\x20call void @exit(i32 noundef 101)\n\
             \x20\x20unreachable\n\
             }\n\n",
        );
    }
}

fn llvm_c_abi_ret(ty: &Type) -> String {
    match ty {
        Type::Unit => "void".into(),
        Type::Bool => "zeroext i1".into(),
        _ => llvm_type(ty),
    }
}

fn llvm_c_abi_param(ty: &Type) -> String {
    match ty {
        Type::Bool => "i1 zeroext".into(),
        _ => llvm_type(ty),
    }
}

fn format_static_init(st: &MirStatic) -> String {
    match &st.ty {
        Type::Bool => if st.init_bool { "1" } else { "0" }.to_string(),
        Type::F32 | Type::F64 => format_llvm_float(st.init_float, &st.ty),
        Type::I8 => format!("{}", st.init_int as i8),
        Type::U8 => format!("{}", st.init_int as u8),
        Type::I16 => format!("{}", st.init_int as i16),
        Type::U16 => format!("{}", st.init_int as u16),
        Type::I32 => format!("{}", st.init_int as i32),
        Type::U32 | Type::Char => format!("{}", st.init_int as u32),
        Type::I64 => format!("{}", st.init_int),
        Type::U64 => format!("{}", st.init_int as u64),
        Type::RawPtr { .. }
        | Type::Ref { .. }
        | Type::Box(_)
        | Type::FnPtr { .. }
        | Type::Closure { .. } => "null".to_string(),
        _ => "zeroinitializer".to_string(),
    }
}

fn format_llvm_bytes(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2 + 4);
    for &b in bytes {
        if (0x20..=0x7E).contains(&b) && b != b'"' && b != b'\\' {
            out.push(b as char);
        } else {
            let _ = write!(out, "\\{:02X}", b);
        }
    }
    out
}

fn is_pointer_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::RawPtr { .. }
            | Type::Ref { .. }
            | Type::Box(_)
            | Type::FnPtr { .. }
            | Type::Closure { .. }
    )
}

fn runtime_intrinsic_ret_type(callee: &str) -> Type {
    match callee {
        "eco_sqlite_col_f64" => Type::F64,
        "sys_uring_disabled_by_env"
        | "sys_uring_probe"
        | "sync_atomic_cas"
        | "sync_mutex_try_lock"
        | "sync_barrier_wait"
        | "sync_sem_try_acquire"
        | "sync_latch_try_wait"
        | "sync_chan_is_closed"
        | "sync_rwlock_try_read_lock"
        | "sync_rwlock_try_write_lock"
        | "task_rt_cancel_token_is_cancelled"
        | "task_rt_current_cancelled"
        | "task_rt_coop_tick"
        | "task_rt_is_cancelled"
        | "task_rt_scope_is_cancelled"
        | "eco_sqlite_is_available"
        | "eco_tls_is_available" => Type::Bool,
        "sync_cpu_relax"
        | "sync_thread_yield"
        | "sync_sleep_ns"
        | "sync_atomic_destroy"
        | "sync_atomic_store"
        | "sync_atomic_fence"
        | "sync_mutex_destroy"
        | "sync_mutex_lock"
        | "sync_mutex_unlock"
        | "sync_mutex_set"
        | "sync_barrier_destroy"
        | "sync_sem_destroy"
        | "sync_sem_acquire"
        | "sync_sem_release"
        | "sync_latch_destroy"
        | "sync_latch_count_down"
        | "sync_latch_wait"
        | "sync_chan_destroy"
        | "sync_chan_close"
        | "sync_rwlock_destroy"
        | "sync_rwlock_read_lock"
        | "sync_rwlock_write_lock"
        | "sync_rwlock_unlock"
        | "sync_rwlock_set"
        | "sync_scope_join"
        | "sync_scope_spawn"
        | "sync_scope_spawn_poll"
        | "sync_thread_spawn_detached"
        | "sync_detached_spawn_poll"
        | "task_rt_cancel_token_cancel"
        | "task_rt_cancel_token_destroy"
        | "task_rt_yield_now"
        | "task_rt_waker_wake"
        | "task_rt_destroy"
        | "task_rt_cancel"
        | "task_rt_handle_destroy"
        | "task_rt_scope_spawn"
        | "task_rt_scope_spawn_poll"
        | "task_rt_scope_spawn_poll_result"
        | "task_rt_scope_spawn_blocking"
        | "task_rt_scope_cancel"
        | "task_rt_scope_join_all"
        | "task_rt_io_op_destroy"
        | "task_rt_io_op_destroy_owned"
        | "task_rt_race_two"
        | "task_rt_with_timeout" => Type::Unit,
        _ => Type::I64,
    }
}

fn emit_typed_spawn_trampolines(
    out: &mut String,
    mir: &MirProgram,
    cgu_functions: &[&MirFunction],
    fn_sigs: &HashMap<String, (&[LocalId], &Type, Vec<Type>)>,
) {
    let mut emitted_tramps: HashSet<String> = HashSet::new();
    for func in cgu_functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    let worker = callee
                        .strip_prefix("sync_scope_spawn_typed::")
                        .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"));
                    if let Some(wname) = worker {
                        if emitted_tramps.insert(wname.to_string()) {
                            if let Some((_, wret_ty, ptypes)) = fn_sigs.get(wname) {
                                if ptypes.len() == 1 {
                                    let pty = &ptypes[0];
                                    let p_layout = layout_of(pty, &mir.layouts);
                                    let p_ll = llvm_type(pty);
                                    let ret_is_agg = is_aggregate(wret_ty);
                                    let _ = writeln!(
                                        out,
                                        "define internal ptr @__ichor_tramp_{}(ptr noundef %__raw) nounwind {{\nentry:",
                                        wname
                                    );
                                    let mut call_args = Vec::new();
                                    if ret_is_agg {
                                        let rl = layout_of(wret_ty, &mir.layouts);
                                        let _ = writeln!(
                                            out,
                                            "  %__sret = alloca {}, align {}",
                                            llvm_type(wret_ty),
                                            rl.align
                                        );
                                        call_args.push(format!(
                                            "ptr noundef nonnull align {} %__sret",
                                            rl.align
                                        ));
                                    }
                                    if is_aggregate(pty) {
                                        let _ = writeln!(
                                            out,
                                            "  %__val = alloca {}, align {}",
                                            p_ll, p_layout.align
                                        );
                                        let _ = writeln!(
                                            out,
                                            "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %__val, ptr align {} %__raw, i64 {}, i1 false)",
                                            p_layout.align, p_layout.align, p_layout.size
                                        );
                                        out.push_str("  call void @free(ptr noundef %__raw)\n");
                                        call_args.push(format!(
                                            "ptr noundef nonnull align {} %__val",
                                            p_layout.align
                                        ));
                                    } else {
                                        let _ = writeln!(
                                            out,
                                            "  %__val = load {}, ptr %__raw, align {}",
                                            p_ll, p_layout.align
                                        );
                                        out.push_str("  call void @free(ptr noundef %__raw)\n");
                                        call_args.push(format!("{} noundef %__val", p_ll));
                                    }
                                    if **wret_ty == Type::Unit || ret_is_agg {
                                        let _ = writeln!(
                                            out,
                                            "  call void @ichor_fn_{}({})",
                                            wname,
                                            call_args.join(", ")
                                        );
                                    } else {
                                        let _ = writeln!(
                                            out,
                                            "  call {} @ichor_fn_{}({})",
                                            llvm_type(wret_ty),
                                            wname,
                                            call_args.join(", ")
                                        );
                                    }
                                    out.push_str("  ret ptr null\n}\n\n");
                                } else if ptypes.len() > 1 {
                                    let field_lls: Vec<String> =
                                        ptypes.iter().map(llvm_type).collect();
                                    let pack_ty = format!("{{ {} }}", field_lls.join(", "));
                                    let ret_is_agg = is_aggregate(wret_ty);
                                    let _ = writeln!(
                                        out,
                                        "define internal ptr @__ichor_tramp_{}(ptr noundef %__raw) nounwind {{\nentry:",
                                        wname
                                    );
                                    let mut call_args = Vec::new();
                                    if ret_is_agg {
                                        let rl = layout_of(wret_ty, &mir.layouts);
                                        let _ = writeln!(
                                            out,
                                            "  %__sret = alloca {}, align {}",
                                            llvm_type(wret_ty),
                                            rl.align
                                        );
                                        call_args.push(format!(
                                            "ptr noundef nonnull align {} %__sret",
                                            rl.align
                                        ));
                                    }
                                    for (idx, pty) in ptypes.iter().enumerate() {
                                        let p_layout = layout_of(pty, &mir.layouts);
                                        let p_ll = &field_lls[idx];
                                        let _ = writeln!(
                                            out,
                                            "  %__fp_{} = getelementptr inbounds {}, ptr %__raw, i32 0, i32 {}",
                                            idx, pack_ty, idx
                                        );
                                        if is_aggregate(pty) {
                                            let _ = writeln!(
                                                out,
                                                "  %__val_{} = alloca {}, align {}",
                                                idx, p_ll, p_layout.align
                                            );
                                            let _ = writeln!(
                                                out,
                                                "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %__val_{}, ptr align {} %__fp_{}, i64 {}, i1 false)",
                                                p_layout.align, idx, p_layout.align, idx, p_layout.size
                                            );
                                            call_args.push(format!(
                                                "ptr noundef nonnull align {} %__val_{}",
                                                p_layout.align, idx
                                            ));
                                        } else {
                                            let _ = writeln!(
                                                out,
                                                "  %__val_{} = load {}, ptr %__fp_{}, align {}",
                                                idx, p_ll, idx, p_layout.align
                                            );
                                            call_args.push(format!("{} noundef %__val_{}", p_ll, idx));
                                        }
                                    }
                                    out.push_str("  call void @free(ptr noundef %__raw)\n");
                                    if **wret_ty == Type::Unit || ret_is_agg {
                                        let _ = writeln!(
                                            out,
                                            "  call void @ichor_fn_{}({})",
                                            wname,
                                            call_args.join(", ")
                                        );
                                    } else {
                                        let _ = writeln!(
                                            out,
                                            "  call {} @ichor_fn_{}({})",
                                            llvm_type(wret_ty),
                                            wname,
                                            call_args.join(", ")
                                        );
                                    }
                                    out.push_str("  ret ptr null\n}\n\n");
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn llvm_type(ty: &Type) -> String {
    match ty {
        Type::I8 | Type::U8 | Type::Bool | Type::Unit | Type::Never | Type::Error => "i8".into(),
        Type::I16 | Type::U16 => "i16".into(),
        Type::I32 | Type::U32 | Type::Char => "i32".into(),
        Type::I64 | Type::U64 => "i64".into(),
        Type::F32 => "float".into(),
        Type::F64 => "double".into(),
        Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)) => {
            "{ ptr, i64 }".into()
        }
        Type::Ref { .. }
        | Type::RawPtr { .. }
        | Type::Box(_)
        | Type::Generic { .. }
        | Type::Tuple(_)
        | Type::Slice(_)
        | Type::FnPtr { .. }
        | Type::Closure { .. }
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

fn mir_place_root_local(place: &Place) -> LocalId {
    match place {
        Place::Local(lid) | Place::Deref(lid) => *lid,
        Place::Static(_) => usize::MAX,
        Place::Field { base, .. } | Place::Index { base, .. } => mir_place_root_local(base),
    }
}

fn mir_place_references_local(place: &Place, target: LocalId) -> bool {
    if mir_place_root_local(place) == target {
        return true;
    }
    match place {
        Place::Local(_) | Place::Static(_) | Place::Deref(_) => false,
        Place::Field { base, .. } => mir_place_references_local(base, target),
        Place::Index { base, index, .. } => {
            mir_place_references_local(base, target) || mir_operand_references_local(index, target)
        }
    }
}

fn mir_operand_references_local(op: &Operand, target: LocalId) -> bool {
    match op {
        Operand::Copy(place) => mir_place_references_local(place, target),
        Operand::Move(lid) => *lid == target,
        _ => false,
    }
}

fn compute_addr_taken(func: &MirFunction) -> Vec<bool> {
    let mut taken = vec![false; func.locals.len()];
    for bb in &func.blocks {
        for stmt in &bb.stmts {
            if let MirStmt::Assign(_, Rvalue::Ref { place, .. }) = stmt {
                let root = mir_place_root_local(place);
                if root < taken.len() {
                    taken[root] = true;
                }
            }
        }
    }
    taken
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalStorage {
    Unused,
    Ssa,
    Stack,
}

fn compute_block_dominators(func: &MirFunction, entry_pos: usize) -> Vec<Vec<bool>> {
    let n = func.blocks.len();
    let mut id_to_pos: HashMap<usize, usize> = HashMap::with_capacity(n);
    for (pos, bb) in func.blocks.iter().enumerate() {
        id_to_pos.insert(bb.id, pos);
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (pos, bb) in func.blocks.iter().enumerate() {
        match bb.terminator {
            Terminator::Goto(t) => {
                if let Some(&tp) = id_to_pos.get(&t) {
                    preds[tp].push(pos);
                }
            }
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                if let Some(&tp) = id_to_pos.get(&then_bb) {
                    preds[tp].push(pos);
                }
                if let Some(&ep) = id_to_pos.get(&else_bb) {
                    preds[ep].push(pos);
                }
            }
            Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap => {}
        }
    }

    // BFS reachability from entry_pos
    let mut reachable = vec![false; n];
    let mut stack = vec![entry_pos];
    reachable[entry_pos] = true;
    while let Some(u) = stack.pop() {
        match func.blocks[u].terminator {
            Terminator::Goto(t) => {
                if let Some(&tp) = id_to_pos.get(&t) {
                    if !reachable[tp] {
                        reachable[tp] = true;
                        stack.push(tp);
                    }
                }
            }
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                for t in [then_bb, else_bb] {
                    if let Some(&tp) = id_to_pos.get(&t) {
                        if !reachable[tp] {
                            reachable[tp] = true;
                            stack.push(tp);
                        }
                    }
                }
            }
            Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap => {}
        }
    }

    let mut dom = vec![vec![true; n]; n];
    dom[entry_pos].fill(false);
    dom[entry_pos][entry_pos] = true;

    let mut changed = true;
    while changed {
        changed = false;
        for b in 0..n {
            if b == entry_pos || !reachable[b] {
                continue;
            }
            let mut new_dom = vec![true; n];
            let mut any_pred = false;
            for &p in &preds[b] {
                if !reachable[p] {
                    continue;
                }
                any_pred = true;
                for i in 0..n {
                    new_dom[i] &= dom[p][i];
                }
            }
            if !any_pred {
                continue;
            }
            new_dom[b] = true;
            if new_dom != dom[b] {
                dom[b] = new_dom;
                changed = true;
            }
        }
    }
    dom
}

fn classify_locals(func: &MirFunction, addr_taken: &[bool]) -> Vec<LocalStorage> {
    let n = func.locals.len();
    if n == 0 {
        return Vec::new();
    }

    let mut is_param = vec![false; n];
    for &pid in &func.params {
        if pid < n {
            is_param[pid] = true;
        }
    }

    let mut force_stack = vec![false; n];
    for (lid, decl) in func.locals.iter().enumerate() {
        if is_aggregate(&decl.ty) || addr_taken.get(lid).copied().unwrap_or(false) {
            force_stack[lid] = true;
        }
    }

    let mut write_count = vec![0usize; n];
    let mut read_count = vec![0usize; n];
    let mut first_write_block: Vec<Option<usize>> = vec![None; n];
    let mut all_writes_same_block = vec![true; n];
    let mut read_blocks: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut read_before_write_blocks: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut written_in_cur_block = vec![0usize; n];

    fn visit_place_reads(
        place: &Place,
        pos: usize,
        force_stack: &mut [bool],
        read_count: &mut [usize],
        read_blocks: &mut [Vec<usize>],
        read_before_write_blocks: &mut [Vec<usize>],
        written_in_cur_block: &[usize],
    ) {
        match place {
            Place::Local(lid) | Place::Deref(lid) => {
                if *lid < read_count.len() {
                    read_count[*lid] += 1;
                    if read_blocks[*lid].last().copied() != Some(pos) {
                        read_blocks[*lid].push(pos);
                    }
                    if written_in_cur_block[*lid] != pos + 1
                        && read_before_write_blocks[*lid].last().copied() != Some(pos)
                    {
                        read_before_write_blocks[*lid].push(pos);
                    }
                }
            }
            Place::Static(_) => {}
            Place::Field {
                base, through_ptr, ..
            } => {
                if !*through_ptr {
                    let root = mir_place_root_local(base);
                    if root < force_stack.len() {
                        force_stack[root] = true;
                    }
                }
                visit_place_reads(
                    base,
                    pos,
                    force_stack,
                    read_count,
                    read_blocks,
                    read_before_write_blocks,
                    written_in_cur_block,
                );
            }
            Place::Index {
                base,
                index,
                through_ptr,
                ..
            } => {
                if !*through_ptr {
                    let root = mir_place_root_local(base);
                    if root < force_stack.len() {
                        force_stack[root] = true;
                    }
                }
                visit_place_reads(
                    base,
                    pos,
                    force_stack,
                    read_count,
                    read_blocks,
                    read_before_write_blocks,
                    written_in_cur_block,
                );
                visit_operand_reads(
                    index,
                    pos,
                    force_stack,
                    read_count,
                    read_blocks,
                    read_before_write_blocks,
                    written_in_cur_block,
                );
            }
        }
    }

    fn visit_operand_reads(
        op: &Operand,
        pos: usize,
        force_stack: &mut [bool],
        read_count: &mut [usize],
        read_blocks: &mut [Vec<usize>],
        read_before_write_blocks: &mut [Vec<usize>],
        written_in_cur_block: &[usize],
    ) {
        match op {
            Operand::Copy(place) => visit_place_reads(
                place,
                pos,
                force_stack,
                read_count,
                read_blocks,
                read_before_write_blocks,
                written_in_cur_block,
            ),
            Operand::Move(lid) if *lid < read_count.len() => {
                read_count[*lid] += 1;
                if read_blocks[*lid].last().copied() != Some(pos) {
                    read_blocks[*lid].push(pos);
                }
                if written_in_cur_block[*lid] != pos + 1
                    && read_before_write_blocks[*lid].last().copied() != Some(pos)
                {
                    read_before_write_blocks[*lid].push(pos);
                }
            }
            _ => {}
        }
    }

    fn visit_simd_reads(
        sop: &SimdOp,
        pos: usize,
        force_stack: &mut [bool],
        read_count: &mut [usize],
        read_blocks: &mut [Vec<usize>],
        read_before_write_blocks: &mut [Vec<usize>],
        written_in_cur_block: &[usize],
    ) {
        let mut ops: Vec<&Operand> = Vec::new();
        match sop {
            SimdOp::Splat { value, .. } => ops.push(value),
            SimdOp::FromArray { array, .. } => ops.push(array),
            SimdOp::ToArray { vector, .. } | SimdOp::Reduce { vector, .. } => ops.push(vector),
            SimdOp::Extract { vector, lane, .. } => {
                ops.push(vector);
                ops.push(lane);
            }
            SimdOp::Insert {
                vector,
                lane,
                value,
                ..
            } => {
                ops.push(vector);
                ops.push(lane);
                ops.push(value);
            }
            SimdOp::Fma { a, b, c, .. } => {
                ops.push(a);
                ops.push(b);
                ops.push(c);
            }
            SimdOp::Cmp { lhs, rhs, .. } => {
                ops.push(lhs);
                ops.push(rhs);
            }
            SimdOp::Select {
                mask,
                on_true,
                on_false,
                ..
            } => {
                ops.push(mask);
                ops.push(on_true);
                ops.push(on_false);
            }
            SimdOp::MaskAny { mask, .. }
            | SimdOp::MaskAll { mask, .. }
            | SimdOp::MaskBitmask { mask, .. } => ops.push(mask),
            SimdOp::Shuffle { a, b, .. } => {
                ops.push(a);
                ops.push(b);
            }
            SimdOp::Load {
                base_ptr, offset, ..
            } => {
                ops.push(base_ptr);
                ops.push(offset);
            }
            SimdOp::MaskedLoad {
                base_ptr,
                offset,
                mask,
                default,
                ..
            } => {
                ops.push(base_ptr);
                ops.push(offset);
                ops.push(mask);
                ops.push(default);
            }
            SimdOp::CpuFeature(_) => {}
        }
        for op in ops {
            visit_operand_reads(
                op,
                pos,
                force_stack,
                read_count,
                read_blocks,
                read_before_write_blocks,
                written_in_cur_block,
            );
        }
    }

    let record_write = |lid: LocalId,
                        pos: usize,
                        write_count: &mut [usize],
                        first_write_block: &mut [Option<usize>],
                        all_writes_same_block: &mut [bool],
                        written_in_cur_block: &mut [usize]| {
        if lid >= n {
            return;
        }
        write_count[lid] += 1;
        match first_write_block[lid] {
            None => first_write_block[lid] = Some(pos),
            Some(prev) if prev != pos => all_writes_same_block[lid] = false,
            Some(_) => {}
        }
        written_in_cur_block[lid] = pos + 1;
    };

    for (pos, bb) in func.blocks.iter().enumerate() {
        for stmt in &bb.stmts {
            match stmt {
                MirStmt::Assign(place, rval) => {
                    match rval {
                        Rvalue::Use(op)
                        | Rvalue::Unary(_, op)
                        | Rvalue::Cast(op, _)
                        | Rvalue::BoxNew { value: op, .. }
                        | Rvalue::ArrayRepeat { value: op, .. } => {
                            visit_operand_reads(
                                op,
                                pos,
                                &mut force_stack,
                                &mut read_count,
                                &mut read_blocks,
                                &mut read_before_write_blocks,
                                &written_in_cur_block,
                            );
                        }
                        Rvalue::Binary(_, l, r) => {
                            visit_operand_reads(
                                l,
                                pos,
                                &mut force_stack,
                                &mut read_count,
                                &mut read_blocks,
                                &mut read_before_write_blocks,
                                &written_in_cur_block,
                            );
                            visit_operand_reads(
                                r,
                                pos,
                                &mut force_stack,
                                &mut read_count,
                                &mut read_blocks,
                                &mut read_before_write_blocks,
                                &written_in_cur_block,
                            );
                        }
                        Rvalue::Ref { place: rplace, .. } => {
                            visit_place_reads(
                                rplace,
                                pos,
                                &mut force_stack,
                                &mut read_count,
                                &mut read_blocks,
                                &mut read_before_write_blocks,
                                &written_in_cur_block,
                            );
                        }
                        Rvalue::StructInit { fields, .. } => {
                            for (_, op) in fields {
                                visit_operand_reads(
                                    op,
                                    pos,
                                    &mut force_stack,
                                    &mut read_count,
                                    &mut read_blocks,
                                    &mut read_before_write_blocks,
                                    &written_in_cur_block,
                                );
                            }
                        }
                        Rvalue::ArrayInit { elems, .. } => {
                            for op in elems {
                                visit_operand_reads(
                                    op,
                                    pos,
                                    &mut force_stack,
                                    &mut read_count,
                                    &mut read_blocks,
                                    &mut read_before_write_blocks,
                                    &written_in_cur_block,
                                );
                            }
                        }
                        Rvalue::SimdOp(sop) => {
                            visit_simd_reads(
                                sop,
                                pos,
                                &mut force_stack,
                                &mut read_count,
                                &mut read_blocks,
                                &mut read_before_write_blocks,
                                &written_in_cur_block,
                            );
                        }
                    }

                    if let Place::Local(lid) = place {
                        if matches!(rval, Rvalue::SimdOp(_)) && *lid < n {
                            force_stack[*lid] = true;
                        }
                        record_write(
                            *lid,
                            pos,
                            &mut write_count,
                            &mut first_write_block,
                            &mut all_writes_same_block,
                            &mut written_in_cur_block,
                        );
                    } else {
                        visit_place_reads(
                            place,
                            pos,
                            &mut force_stack,
                            &mut read_count,
                            &mut read_blocks,
                            &mut read_before_write_blocks,
                            &written_in_cur_block,
                        );
                    }
                }
                MirStmt::Call { dest, args, .. } => {
                    for arg in args {
                        visit_operand_reads(
                            arg,
                            pos,
                            &mut force_stack,
                            &mut read_count,
                            &mut read_blocks,
                            &mut read_before_write_blocks,
                            &written_in_cur_block,
                        );
                    }
                    if let Some(lid) = dest {
                        record_write(
                            *lid,
                            pos,
                            &mut write_count,
                            &mut first_write_block,
                            &mut all_writes_same_block,
                            &mut written_in_cur_block,
                        );
                    }
                }
                MirStmt::CallIndirect { dest, callee, args } => {
                    visit_operand_reads(
                        callee,
                        pos,
                        &mut force_stack,
                        &mut read_count,
                        &mut read_blocks,
                        &mut read_before_write_blocks,
                        &written_in_cur_block,
                    );
                    for arg in args {
                        visit_operand_reads(
                            arg,
                            pos,
                            &mut force_stack,
                            &mut read_count,
                            &mut read_blocks,
                            &mut read_before_write_blocks,
                            &written_in_cur_block,
                        );
                    }
                    if let Some(lid) = dest {
                        record_write(
                            *lid,
                            pos,
                            &mut write_count,
                            &mut first_write_block,
                            &mut all_writes_same_block,
                            &mut written_in_cur_block,
                        );
                    }
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    ..
                } => {
                    visit_operand_reads(
                        base_ptr,
                        pos,
                        &mut force_stack,
                        &mut read_count,
                        &mut read_blocks,
                        &mut read_before_write_blocks,
                        &written_in_cur_block,
                    );
                    visit_operand_reads(
                        offset,
                        pos,
                        &mut force_stack,
                        &mut read_count,
                        &mut read_blocks,
                        &mut read_before_write_blocks,
                        &written_in_cur_block,
                    );
                    if let Some(m) = mask {
                        visit_operand_reads(
                            m,
                            pos,
                            &mut force_stack,
                            &mut read_count,
                            &mut read_blocks,
                            &mut read_before_write_blocks,
                            &written_in_cur_block,
                        );
                    }
                    visit_operand_reads(
                        value,
                        pos,
                        &mut force_stack,
                        &mut read_count,
                        &mut read_blocks,
                        &mut read_before_write_blocks,
                        &written_in_cur_block,
                    );
                }
                MirStmt::BoundsCheck { index, .. } => {
                    visit_operand_reads(
                        index,
                        pos,
                        &mut force_stack,
                        &mut read_count,
                        &mut read_blocks,
                        &mut read_before_write_blocks,
                        &written_in_cur_block,
                    );
                }
                MirStmt::Drop { place, .. } => {
                    let root = mir_place_root_local(place);
                    if root < n {
                        force_stack[root] = true;
                    }
                    visit_place_reads(
                        place,
                        pos,
                        &mut force_stack,
                        &mut read_count,
                        &mut read_blocks,
                        &mut read_before_write_blocks,
                        &written_in_cur_block,
                    );
                }
            }
        }
        match &bb.terminator {
            Terminator::Branch { cond, .. } => {
                visit_operand_reads(
                    cond,
                    pos,
                    &mut force_stack,
                    &mut read_count,
                    &mut read_blocks,
                    &mut read_before_write_blocks,
                    &written_in_cur_block,
                );
            }
            Terminator::Return(Some(op)) => {
                visit_operand_reads(
                    op,
                    pos,
                    &mut force_stack,
                    &mut read_count,
                    &mut read_blocks,
                    &mut read_before_write_blocks,
                    &written_in_cur_block,
                );
            }
            Terminator::Goto(_)
            | Terminator::Return(None)
            | Terminator::Unreachable
            | Terminator::Trap => {}
        }
    }
    let entry_pos = func.blocks.iter().position(|b| b.id == 0);
    let mut dom_cache: Option<Vec<Vec<bool>>> = None;

    let mut storage = vec![LocalStorage::Stack; n];
    for lid in 0..n {
        if write_count[lid] == 0 && read_count[lid] == 0 {
            storage[lid] = LocalStorage::Unused;
            continue;
        }
        if force_stack[lid] {
            storage[lid] = LocalStorage::Stack;
            continue;
        }
        if is_param[lid] {
            storage[lid] = if write_count[lid] == 0 {
                LocalStorage::Ssa
            } else {
                LocalStorage::Stack
            };
            continue;
        }
        if write_count[lid] == 0 {
            storage[lid] = LocalStorage::Stack;
            continue;
        }
        let def_pos = first_write_block[lid].unwrap();
        let read_before_write_in_def = read_before_write_blocks[lid].contains(&def_pos);
        if read_before_write_in_def {
            storage[lid] = LocalStorage::Stack;
            continue;
        }
        // Single-block scalar local (all writes and reads in def_pos)
        if all_writes_same_block[lid] && read_blocks[lid].iter().all(|&b| b == def_pos) {
            storage[lid] = LocalStorage::Ssa;
            continue;
        }
        // Single-definition scalar local whose defining block dominates all reading blocks
        // and precedes them in emission order.
        if write_count[lid] == 1 && read_blocks[lid].iter().all(|&use_pos| use_pos >= def_pos) {
            if Some(def_pos) == entry_pos {
                storage[lid] = LocalStorage::Ssa;
                continue;
            }
            if let Some(ep) = entry_pos {
                let dom = dom_cache.get_or_insert_with(|| compute_block_dominators(func, ep));
                if read_blocks[lid].iter().all(|&use_pos| dom[use_pos][def_pos]) {
                    storage[lid] = LocalStorage::Ssa;
                    continue;
                }
            }
        }
        storage[lid] = LocalStorage::Stack;
    }

    storage
}

struct FnEmitter<'a> {
    out: &'a mut String,
    mir: &'a MirProgram,
    func: &'a MirFunction,
    structs: &'a HashMap<String, StructInfo>,
    fn_sigs: &'a HashMap<String, (&'a [LocalId], &'a Type, Vec<Type>)>,
    extern_sigs: &'a HashMap<String, (&'a [Type], &'a Type)>,
    intrinsics: &'a mut BTreeSet<String>,
    used_helpers: &'a mut BTreeSet<&'static str>,
    str_globals: &'a mut Vec<String>,
    next_str_id: &'a mut usize,
    target: &'a TargetConfig,
    overflow_checks: bool,
    next_reg: usize,
    addr_taken: Vec<bool>,
    local_storage: Vec<LocalStorage>,
    ssa_vals: Vec<Option<String>>,
}

impl<'a> FnEmitter<'a> {
    fn is_ssa_local(&self, lid: LocalId) -> bool {
        self.local_storage.get(lid).copied() == Some(LocalStorage::Ssa)
    }

    fn read_ssa_local(&self, lid: LocalId) -> String {
        if self.func.locals[lid].ty == Type::Unit {
            return "0".to_string();
        }
        self.ssa_vals[lid]
            .clone()
            .unwrap_or_else(|| "zeroinitializer".to_string())
    }

    fn emit_store_local(&mut self, lid: LocalId, ll_ty: &str, val: &str, align: usize) {
        if self.is_ssa_local(lid) {
            if self.func.locals[lid].ty != Type::Unit {
                self.ssa_vals[lid] = Some(val.to_string());
            }
        } else if self.local_storage.get(lid).copied() == Some(LocalStorage::Stack) {
            let _ = writeln!(
                self.out,
                "  store {} {}, ptr %_l{}, align {}",
                ll_ty, val, lid, align
            );
        }
    }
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
        let linkage = if is_internal { "internal " } else { "" };
        self.emit_function_with_linkage(sym_name, attr_group, linkage);
    }

    fn emit_function_with_linkage(&mut self, sym_name: &str, attr_group: &str, linkage: &str) {
        self.addr_taken = compute_addr_taken(self.func);
        self.local_storage = classify_locals(self.func, &self.addr_taken);
        self.ssa_vals = vec![None; self.func.locals.len()];
        let ret_is_agg = is_aggregate(&self.func.return_type);
        let ret_str = if self.func.return_type == Type::Unit || ret_is_agg {
            "void".to_string()
        } else {
            format!("noundef {}", llvm_type(&self.func.return_type))
        };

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

        // Allocate stack slots only for live locals that require stack storage
        let mut has_lifetime_locals = false;
        for decl in &self.func.locals {
            if self.local_storage[decl.id] != LocalStorage::Stack {
                continue;
            }
            let align = self.alloca_align(&decl.ty);
            let ll_ty = llvm_type(&decl.ty);
            let _ = writeln!(
                self.out,
                "  %_l{} = alloca {}, align {}",
                decl.id, ll_ty, align
            );
        }
        // Emit @llvm.lifetime.start.p0 for non-parameter aggregate stack slots so LLVM can
        // overlap stack frames aggressively when inlining functions into loops.
        for decl in &self.func.locals {
            if self.local_storage[decl.id] != LocalStorage::Stack
                || self.func.params.contains(&decl.id)
                || !is_aggregate(&decl.ty)
                || matches!(decl.ty, Type::Simd { .. })
            {
                continue;
            }
            let size = self.layout(&decl.ty).size;
            if size > 0 {
                has_lifetime_locals = true;
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.lifetime.start.p0(i64 {}, ptr %_l{})",
                    size, decl.id
                );
            }
        }
        if has_lifetime_locals {
            self.intrinsics.insert(
                "declare void @llvm.lifetime.start.p0(i64 immarg, ptr nocapture)".to_string(),
            );
            self.intrinsics.insert(
                "declare void @llvm.lifetime.end.p0(i64 immarg, ptr nocapture)".to_string(),
            );
        }

        // Bind incoming parameters to SSA values or copy into local stack slots
        for &pid in &self.func.params {
            let decl = &self.func.locals[pid];
            match self.local_storage[pid] {
                LocalStorage::Unused => continue,
                LocalStorage::Ssa => {
                    self.ssa_vals[pid] = Some(format!("%_p{}", decl.id));
                    continue;
                }
                LocalStorage::Stack => {}
            }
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
                let _ = writeln!(self.out, "  br label %bb{}", target);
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
                    self.emit_lifetime_ends();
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
                    self.emit_lifetime_ends();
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
                    self.emit_lifetime_ends();
                    self.out.push_str("  ret void\n");
                } else if let Some(op) = opt {
                    let (v, _) = self.emit_scalar_operand(op);
                    self.emit_lifetime_ends();
                    let _ = writeln!(
                        self.out,
                        "  ret {} {}",
                        llvm_type(&self.func.return_type),
                        v
                    );
                } else {
                    self.emit_lifetime_ends();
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
                    self.out.push_str("  call void @llvm.trap()\n");
                    self.out.push_str("  unreachable\n");
                }
            }
            Terminator::Trap => {
                self.out.push_str("  call void @llvm.trap()\n");
                self.out.push_str("  unreachable\n");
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
            MirStmt::CallIndirect { dest, callee, args } => {
                self.emit_call_indirect(*dest, callee, args);
            }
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
                if let Place::Local(lid) = place {
                    if self.is_ssa_local(*lid) {
                        let dst_ty = self.func.locals[*lid].ty.clone();
                        if let Some(val) = self.emit_scalar_rvalue(&dst_ty, rval) {
                            self.ssa_vals[*lid] = Some(val);
                        }
                        return;
                    }
                }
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

    fn emit_dynamic_simd_bounds_check(&mut self, off_i64: &str, len_i64: &str, lanes: usize) {
        let uid = self.next_reg;
        self.next_reg += 1;
        let trap_bb = format!("simd_oob_{}", uid);
        let check2_bb = format!("simd_chk2_{}", uid);
        let ok_bb = format!("simd_ok_{}", uid);
        let too_short = self.fresh();
        let _ = writeln!(
            self.out,
            "  {} = icmp slt i64 {}, {}",
            too_short, len_i64, lanes
        );
        let _ = writeln!(
            self.out,
            "  br i1 {}, label %{}, label %{}",
            too_short, trap_bb, check2_bb
        );
        let _ = writeln!(self.out, "{}:", check2_bb);
        let max_off = self.fresh();
        let oob = self.fresh();
        let _ = writeln!(self.out, "  {} = sub i64 {}, {}", max_off, len_i64, lanes);
        let _ = writeln!(self.out, "  {} = icmp ugt i64 {}, {}", oob, off_i64, max_off);
        let _ = writeln!(
            self.out,
            "  br i1 {}, label %{}, label %{}",
            oob, trap_bb, ok_bb
        );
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
        let (raw_val, base_ty) = self.emit_scalar_operand(base_ptr);
        let off_i64 = self.emit_offset_as_i64(offset);
        let (vec_val, _) = self.emit_value_operand(value);
        let is_slice = matches!(base_ty, Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)));
        let ptr_val = if is_slice {
            let p = self.fresh();
            let len_v = self.fresh();
            let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", p, raw_val);
            let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", len_v, raw_val);
            self.emit_dynamic_simd_bounds_check(&off_i64, &len_v, lanes);
            p
        } else {
            let max_off = arr_len.saturating_sub(lanes);
            self.emit_bounds_check(&off_i64, max_off);
            raw_val
        };

        let elem_ll = llvm_type(elem);
        let elem_l = self.layout(elem);
        let mem_align = if is_slice { 1 } else { elem_l.align };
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
                intr, vec_ll, vec_val, gep, mem_align, lanes, m_i1
            );
        } else {
            let _ = writeln!(
                self.out,
                "  store {} {}, ptr {}, align {}",
                vec_ll, vec_val, gep, mem_align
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
                        BinaryOp::Ne => "une",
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
                let (raw_val, base_ty) = self.emit_scalar_operand(base_ptr);
                let off_i64 = self.emit_offset_as_i64(offset);
                let is_slice = matches!(base_ty, Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)));
                let ptr_val = if is_slice {
                    let p = self.fresh();
                    let len_v = self.fresh();
                    let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", p, raw_val);
                    let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", len_v, raw_val);
                    self.emit_dynamic_simd_bounds_check(&off_i64, &len_v, lanes);
                    p
                } else {
                    let max_off = arr_len.saturating_sub(lanes);
                    self.emit_bounds_check(&off_i64, max_off);
                    raw_val
                };

                let elem_ll = llvm_type(elem);
                let elem_l = self.layout(elem);
                let mem_align = if is_slice { 1 } else { elem_l.align };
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
                    v, vec_ll, gep, mem_align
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
                let (raw_val, base_ty) = self.emit_scalar_operand(base_ptr);
                let off_i64 = self.emit_offset_as_i64(offset);
                let (m_i8, _) = self.emit_value_operand(mask);
                let (def_v, _) = self.emit_value_operand(default);
                let is_slice = matches!(base_ty, Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)));
                let ptr_val = if is_slice {
                    let p = self.fresh();
                    let len_v = self.fresh();
                    let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", p, raw_val);
                    let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", len_v, raw_val);
                    self.emit_dynamic_simd_bounds_check(&off_i64, &len_v, lanes);
                    p
                } else {
                    let max_off = arr_len.saturating_sub(lanes);
                    self.emit_bounds_check(&off_i64, max_off);
                    raw_val
                };

                let elem_ll = llvm_type(elem);
                let elem_l = self.layout(elem);
                let mem_align = if is_slice { 1 } else { elem_l.align };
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
                    v, vec_ll, intr, gep, mem_align, lanes, m_i1, vec_ll, def_v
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
                if name == "MutexGuard"
                    || name == "RwLockReadGuard"
                    || name == "RwLockWriteGuard"
                {
                    if let Some(sl) = self.mir.layouts.get(name).cloned() {
                        if let Some((idx, _)) = sl
                            .fields
                            .iter()
                            .enumerate()
                            .find(|(_, f)| f.name == "handle")
                        {
                            let fptr = self.fresh();
                            let hval = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {} = getelementptr inbounds %struct.{}, ptr {}, i32 0, i32 {}",
                                fptr, name, slot_ptr, idx
                            );
                            let _ = writeln!(
                                self.out,
                                "  {} = load i64, ptr {}, align 8",
                                hval, fptr
                            );
                            let unlock_sym = if name == "MutexGuard" {
                                "@ichor_sync_mutex_unlock"
                            } else {
                                "@ichor_sync_rwlock_unlock"
                            };
                            self.intrinsics
                                .insert(format!("declare void {}(i64)", unlock_sym));
                            let _ =
                                writeln!(self.out, "  call void {}(i64 {})", unlock_sym, hval);
                        }
                    }
                } else if let Some(sl) = self.mir.layouts.get(name).cloned() {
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
            Type::Array { elem, len }
                if elem.needs_drop(self.structs) => {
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
            _ => {}
        }
    }

    fn emit_call_indirect(&mut self, dest: Option<LocalId>, callee: &Operand, args: &[Operand]) {
        let (fp_val, fp_ty) = self.emit_scalar_operand(callee);
        let ret_ty = match dest {
            Some(d) => self.func.locals[d].ty.clone(),
            None => Type::Unit,
        };
        let param_tys: Vec<Type> = match fp_ty {
            Type::FnPtr { params, .. } if params.len() == args.len() => params,
            _ => args.iter().map(|a| self.infer_operand_type(a)).collect(),
        };
        let ret_is_agg = is_aggregate(&ret_ty);
        let mut sret_staging: Option<(String, LocalId)> = None;
        let mut call_args = Vec::new();
        if ret_is_agg {
            let l = self.layout(&ret_ty);
            let sret_ptr = if let Some(d) = dest {
                let needs_staging = self.addr_taken.get(d).copied().unwrap_or(false)
                    || args.iter().any(|a| mir_operand_references_local(a, d));
                if needs_staging {
                    let tmp = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = alloca {}, align {}",
                        tmp,
                        llvm_type(&ret_ty),
                        l.align
                    );
                    sret_staging = Some((tmp.clone(), d));
                    tmp
                } else {
                    format!("%_l{}", d)
                }
            } else {
                let tmp = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = alloca {}, align {}",
                    tmp,
                    llvm_type(&ret_ty),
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
        if ret_ty == Type::Unit || ret_is_agg {
            let _ = writeln!(self.out, "  call void {}({})", fp_val, call_args.join(", "));
            if let Some((tmp_ptr, d)) = sret_staging {
                let l = self.layout(&ret_ty);
                if matches!(ret_ty, Type::Simd { .. }) {
                    let v = self.fresh();
                    let ll = llvm_type(&ret_ty);
                    let _ = writeln!(
                        self.out,
                        "  {} = load {}, ptr {}, align {}",
                        v, ll, tmp_ptr, l.align
                    );
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr %_l{}, align {}",
                        ll, v, d, l.align
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %_l{}, ptr align {} {}, i64 {}, i1 false)",
                        l.align, d, l.align, tmp_ptr, l.size
                    );
                }
            }
        } else {
            let r = self.fresh();
            let ll_ret = llvm_type(&ret_ty);
            let _ = writeln!(
                self.out,
                "  {} = call {} {}({})",
                r,
                ll_ret,
                fp_val,
                call_args.join(", ")
            );
            if let Some(d) = dest {
                let l = self.layout(&ret_ty);
                self.emit_store_local(d, &ll_ret, &r, l.align);
            }
        }
    }

    fn infer_operand_type(&self, op: &Operand) -> Type {
        match op {
            Operand::ConstInt(_, ty) | Operand::ConstFloat(_, ty) => ty.clone(),
            Operand::ConstBool(_) => Type::Bool,
            Operand::ConstStr(_) => Type::Str,
            Operand::ConstCStr(_) => Type::RawPtr {
                mutable: false,
                inner: Box::new(Type::U8),
            },
            Operand::FnAddr(_) => Type::FnPtr {
                params: Vec::new(),
                ret: Box::new(Type::Unit),
                effects: Vec::new(),
                is_unsafe: false,
                is_extern: false,
            },
            Operand::Unit => Type::Unit,
            Operand::Move(lid) | Operand::Copy(Place::Local(lid)) => self
                .func
                .locals
                .get(*lid)
                .map(|l| l.ty.clone())
                .unwrap_or(Type::I64),
            Operand::Copy(Place::Static(name)) => self
                .mir
                .statics
                .iter()
                .find(|s| s.name == *name)
                .map(|s| s.ty.clone())
                .unwrap_or(Type::I64),
            Operand::Copy(Place::Field {
                struct_name, field, ..
            }) => self
                .mir
                .layouts
                .get(struct_name)
                .and_then(|sl| sl.fields.iter().find(|f| f.name == *field))
                .map(|f| f.ty.clone())
                .unwrap_or(Type::I64),
            Operand::Copy(Place::Deref(lid)) => self
                .func
                .locals
                .get(*lid)
                .map(|l| match &l.ty {
                    Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                        (**inner).clone()
                    }
                    other => other.clone(),
                })
                .unwrap_or(Type::I64),
            Operand::Copy(_) => Type::I64,
        }
    }

    fn emit_c_abi_call(
        &mut self,
        dest: Option<LocalId>,
        sym: &str,
        args: &[Operand],
        param_tys: &[Type],
        ret_ty: &Type,
    ) {
        let mut call_args = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let (aval, aty) = self.emit_scalar_operand(arg);
            let expected_ty = param_tys.get(i).unwrap_or(&aty);
            if *expected_ty == Type::Bool {
                let b1 = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp ne i8 {}, 0", b1, aval);
                call_args.push(format!("i1 zeroext {}", b1));
            } else {
                call_args.push(format!("{} {}", llvm_type(expected_ty), aval));
            }
        }
        if *ret_ty == Type::Unit {
            let _ = writeln!(self.out, "  call void {}({})", sym, call_args.join(", "));
        } else if *ret_ty == Type::Bool {
            let raw = self.fresh();
            let _ = writeln!(
                self.out,
                "  {} = call zeroext i1 {}({})",
                raw,
                sym,
                call_args.join(", ")
            );
            if let Some(d) = dest {
                let b8 = self.fresh();
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", b8, raw);
                self.emit_store_local(d, "i8", &b8, 1);
            }
        } else {
            let r = self.fresh();
            let ll_ret = llvm_type(ret_ty);
            let _ = writeln!(
                self.out,
                "  {} = call {} {}({})",
                r,
                ll_ret,
                sym,
                call_args.join(", ")
            );
            if let Some(d) = dest {
                let l = self.layout(ret_ty);
                self.emit_store_local(d, &ll_ret, &r, l.align);
            }
        }
    }

    fn emit_mem_intrinsic(&mut self, dest: Option<LocalId>, callee: &str, args: &[Operand]) -> bool {
        match callee {
            "mem_alloc" => {
                let (size_v, _) = self.emit_scalar_operand(&args[0]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let ok_bb = format!("malloc_ok_{}", uid);
                let zero_bb = format!("malloc_zero_{}", uid);
                let done_bb = format!("malloc_done_{}", uid);
                let cmp = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp sgt i64 {}, 0", cmp, size_v);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", cmp, ok_bb, zero_bb);
                let _ = writeln!(self.out, "{}:", ok_bb);
                let raw_p = self.fresh();
                let addr = self.fresh();
                let _ = writeln!(self.out, "  {} = call noalias ptr @malloc(i64 noundef {})", raw_p, size_v);
                let _ = writeln!(self.out, "  {} = ptrtoint ptr {} to i64", addr, raw_p);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", zero_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ {}, %{} ], [ 0, %{} ]",
                    res, addr, ok_bb, zero_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &res, 8);
                }
                true
            }
            "mem_realloc" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let (new_sz, _) = self.emit_scalar_operand(&args[2]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let ok_bb = format!("realloc_ok_{}", uid);
                let zero_bb = format!("realloc_zero_{}", uid);
                let done_bb = format!("realloc_done_{}", uid);
                let cmp = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp sgt i64 {}, 0", cmp, new_sz);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", cmp, ok_bb, zero_bb);
                let _ = writeln!(self.out, "{}:", ok_bb);
                let old_p = self.fresh();
                let new_p = self.fresh();
                let addr = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", old_p, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = call ptr @realloc(ptr noundef {}, i64 noundef {})",
                    new_p, old_p, new_sz
                );
                let _ = writeln!(self.out, "  {} = ptrtoint ptr {} to i64", addr, new_p);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", zero_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ {}, %{} ], [ 0, %{} ]",
                    res, addr, ok_bb, zero_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &res, 8);
                }
                true
            }
            "mem_dealloc" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let do_free = format!("free_do_{}", uid);
                let done_bb = format!("free_done_{}", uid);
                let nz = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp ne i64 {}, 0", nz, ptr_v);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", nz, do_free, done_bb);
                let _ = writeln!(self.out, "{}:", do_free);
                let p = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, ptr_v);
                let _ = writeln!(self.out, "  call void @free(ptr noundef {})", p);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                true
            }
            "mem_read_i64" | "mem_read_u64" | "buf_read_i64" | "buf_read_u64" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let idx_v = self.emit_offset_as_i64(&args[1]);
                let base = self.fresh();
                let gep = self.fresh();
                let val = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds i64, ptr {}, i64 {}",
                    gep, base, idx_v
                );
                let _ = writeln!(self.out, "  {} = load i64, ptr {}, align 8", val, gep);
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &val, 8);
                }
                true
            }
            "mem_write_i64" | "mem_write_u64" | "buf_write_i64" | "buf_write_u64" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let idx_v = self.emit_offset_as_i64(&args[1]);
                let (val_v, _) = self.emit_scalar_operand(&args[2]);
                let base = self.fresh();
                let gep = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds i64, ptr {}, i64 {}",
                    gep, base, idx_v
                );
                let _ = writeln!(self.out, "  store i64 {}, ptr {}, align 8", val_v, gep);
                true
            }
            "mem_read_u8" | "buf_read_u8" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let idx_v = self.emit_offset_as_i64(&args[1]);
                let base = self.fresh();
                let gep = self.fresh();
                let b = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds i8, ptr {}, i64 {}",
                    gep, base, idx_v
                );
                let _ = writeln!(self.out, "  {} = load i8, ptr {}, align 1", b, gep);
                if let Some(d) = dest {
                    if matches!(self.func.locals[d].ty, Type::I8 | Type::U8) {
                        self.emit_store_local(d, "i8", &b, 1);
                    } else {
                        let ext = self.fresh();
                        let _ = writeln!(self.out, "  {} = zext i8 {} to i64", ext, b);
                        self.emit_store_local(d, "i64", &ext, 8);
                    }
                }
                true
            }
            "mem_write_u8" | "buf_write_u8" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let idx_v = self.emit_offset_as_i64(&args[1]);
                let (val_v, val_ty) = self.emit_scalar_operand(&args[2]);
                let base = self.fresh();
                let gep = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr inbounds i8, ptr {}, i64 {}",
                    gep, base, idx_v
                );
                let byte_v = if matches!(val_ty, Type::I8 | Type::U8 | Type::Bool) {
                    val_v
                } else {
                    let tr = self.fresh();
                    let _ = writeln!(self.out, "  {} = trunc {} {} to i8", tr, llvm_type(&val_ty), val_v);
                    tr
                };
                let _ = writeln!(self.out, "  store i8 {}, ptr {}, align 1", byte_v, gep);
                true
            }
            "mem_slice" | "mem_slice_mut" | "buf_as_slice" | "buf_as_slice_mut"
            | "buf_as_slice_u8" | "buf_as_slice_u8_mut" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let len_v = self.emit_offset_as_i64(&args[1]);
                let p = self.fresh();
                let s1 = self.fresh();
                let s2 = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = insertvalue {{ ptr, i64 }} poison, ptr {}, 0",
                    s1, p
                );
                let _ = writeln!(
                    self.out,
                    "  {} = insertvalue {{ ptr, i64 }} {}, i64 {}, 1",
                    s2, s1, len_v
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "{ ptr, i64 }", &s2, 8);
                }
                true
            }
            "mem_read" | "buf_read" => {
                if let Some(d) = dest {
                    let dst_ty = self.func.locals[d].ty.clone();
                    let elem_l = self.layout(&dst_ty);
                    let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                    let idx_v = self.emit_offset_as_i64(&args[1]);
                    let byte_off = self.fresh();
                    let base = self.fresh();
                    let gep = self.fresh();
                    let _ = writeln!(self.out, "  {} = mul i64 {}, {}", byte_off, idx_v, elem_l.size);
                    let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                    let _ = writeln!(
                        self.out,
                        "  {} = getelementptr i8, ptr {}, i64 {}",
                        gep, base, byte_off
                    );
                    if is_aggregate(&dst_ty) {
                        let _ = writeln!(
                            self.out,
                            "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %_l{}, ptr align 1 {}, i64 {}, i1 false)",
                            elem_l.align, d, gep, elem_l.size
                        );
                    } else {
                        let ll_ty = llvm_type(&dst_ty);
                        let val = self.fresh();
                        let _ = writeln!(self.out, "  {} = load {}, ptr {}, align 1", val, ll_ty, gep);
                        self.emit_store_local(d, &ll_ty, &val, elem_l.align);
                    }
                }
                true
            }
            "mem_write" | "buf_write" => {
                let val_ty = self.infer_operand_type(&args[2]);
                let elem_l = self.layout(&val_ty);
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let idx_v = self.emit_offset_as_i64(&args[1]);
                let byte_off = self.fresh();
                let base = self.fresh();
                let gep = self.fresh();
                let _ = writeln!(self.out, "  {} = mul i64 {}, {}", byte_off, idx_v, elem_l.size);
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                let _ = writeln!(
                    self.out,
                    "  {} = getelementptr i8, ptr {}, i64 {}",
                    gep, base, byte_off
                );
                if is_aggregate(&val_ty) {
                    let (src_ptr, _) = self.emit_aggregate_ptr(&args[2]);
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr align 1 {}, ptr align {} {}, i64 {}, i1 false)",
                        gep, elem_l.align, src_ptr, elem_l.size
                    );
                } else {
                    let (val_v, _) = self.emit_scalar_operand(&args[2]);
                    let ll_ty = llvm_type(&val_ty);
                    let _ = writeln!(self.out, "  store {} {}, ptr {}, align 1", ll_ty, val_v, gep);
                }
                true
            }
            "mem_ref" | "mem_ref_mut" | "buf_ref" | "buf_ref_mut" => {
                if let Some(d) = dest {
                    let dst_ty = self.func.locals[d].ty.clone();
                    let inner_ty = match &dst_ty {
                        Type::Ref { inner, .. } => inner.as_ref(),
                        other => other,
                    };
                    let elem_l = self.layout(inner_ty);
                    let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                    let idx_v = self.emit_offset_as_i64(&args[1]);
                    let byte_off = self.fresh();
                    let base = self.fresh();
                    let gep = self.fresh();
                    let _ = writeln!(self.out, "  {} = mul i64 {}, {}", byte_off, idx_v, elem_l.size);
                    let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", base, ptr_v);
                    let _ = writeln!(
                        self.out,
                        "  {} = getelementptr i8, ptr {}, i64 {}",
                        gep, base, byte_off
                    );
                    self.emit_store_local(d, "ptr", &gep, 8);
                }
                true
            }
            "mem_copy_bytes" | "buf_copy_bytes" => {
                let (dst_v, _) = self.emit_scalar_operand(&args[0]);
                let (src_v, _) = self.emit_scalar_operand(&args[1]);
                let len_v = self.emit_offset_as_i64(&args[2]);
                self.intrinsics.insert(
                    "declare void @llvm.memmove.p0.p0.i64(ptr nocapture writeonly, ptr nocapture readonly, i64, i1 immarg)".to_string(),
                );
                let uid = self.next_reg;
                self.next_reg += 1;
                let do_bb = format!("memmove_do_{}", uid);
                let done_bb = format!("memmove_done_{}", uid);
                let cmp = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp sgt i64 {}, 0", cmp, len_v);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", cmp, do_bb, done_bb);
                let _ = writeln!(self.out, "{}:", do_bb);
                let dp = self.fresh();
                let sp = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", dp, dst_v);
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", sp, src_v);
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memmove.p0.p0.i64(ptr {}, ptr {}, i64 {}, i1 false)",
                    dp, sp, len_v
                );
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                true
            }
            "mem_zero_bytes" | "buf_zero_bytes" => {
                let (dst_v, _) = self.emit_scalar_operand(&args[0]);
                let len_v = self.emit_offset_as_i64(&args[1]);
                self.intrinsics.insert(
                    "declare void @llvm.memset.p0.i64(ptr nocapture writeonly, i8, i64, i1 immarg)"
                        .to_string(),
                );
                let uid = self.next_reg;
                self.next_reg += 1;
                let do_bb = format!("memset_do_{}", uid);
                let done_bb = format!("memset_done_{}", uid);
                let cmp = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp sgt i64 {}, 0", cmp, len_v);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", cmp, do_bb, done_bb);
                let _ = writeln!(self.out, "{}:", do_bb);
                let dp = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", dp, dst_v);
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memset.p0.i64(ptr {}, i8 0, i64 {}, i1 false)",
                    dp, len_v
                );
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                true
            }
            _ => false,
        }
    }

    fn emit_lifetime_ends(&mut self) {
        for decl in &self.func.locals {
            if self.local_storage[decl.id] != LocalStorage::Stack
                || self.func.params.contains(&decl.id)
                || !is_aggregate(&decl.ty)
                || matches!(decl.ty, Type::Simd { .. })
            {
                continue;
            }
            let size = self.layout(&decl.ty).size;
            if size > 0 {
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.lifetime.end.p0(i64 {}, ptr %_l{})",
                    size, decl.id
                );
            }
        }
    }

    fn emit_fast_arith_intrinsic(
        &mut self,
        dest: Option<LocalId>,
        callee: &str,
        args: &[Operand],
    ) -> bool {
        match callee {
            "wrapping_add_u64" | "wrapping_add" if args.len() == 2 => {
                let (a, _) = self.emit_scalar_operand(&args[0]);
                let (b, _) = self.emit_scalar_operand(&args[1]);
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = add i64 {}, {}", r, a, b);
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &r, 8);
                }
                true
            }
            "wrapping_sub_u64" | "wrapping_sub" if args.len() == 2 => {
                let (a, _) = self.emit_scalar_operand(&args[0]);
                let (b, _) = self.emit_scalar_operand(&args[1]);
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = sub i64 {}, {}", r, a, b);
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &r, 8);
                }
                true
            }
            "wrapping_mul_u64" | "wrapping_mul" if args.len() == 2 => {
                let (a, _) = self.emit_scalar_operand(&args[0]);
                let (b, _) = self.emit_scalar_operand(&args[1]);
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = mul i64 {}, {}", r, a, b);
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &r, 8);
                }
                true
            }
            "hash_map_ctz16" if args.len() == 1 => {
                let (bits, _) = self.emit_scalar_operand(&args[0]);
                self.intrinsics
                    .insert("declare i64 @llvm.cttz.i64(i64, i1 immarg)".to_string());
                let guarded = self.fresh();
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = or i64 {}, 65536", guarded, bits);
                let _ = writeln!(
                    self.out,
                    "  {} = call i64 @llvm.cttz.i64(i64 {}, i1 true)",
                    r, guarded
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &r, 8);
                }
                true
            }
            _ => false,
        }
    }

    fn emit_str_intrinsic(&mut self, dest: Option<LocalId>, callee: &str, args: &[Operand]) -> bool {
        match callee {
            "print_str" => {
                self.used_helpers.insert("ichor_print_str");
                let (v, _) = self.emit_scalar_operand(&args[0]);
                let _ = writeln!(self.out, "  call void @ichor_print_str({{ ptr, i64 }} {})", v);
                true
            }
            "println_str" => {
                self.used_helpers.insert("ichor_println_str");
                let (v, _) = self.emit_scalar_operand(&args[0]);
                let _ = writeln!(self.out, "  call void @ichor_println_str({{ ptr, i64 }} {})", v);
                true
            }
            "rt_panic_str" => {
                self.used_helpers.insert("ichor_rt_panic_str");
                let (v, _) = self.emit_scalar_operand(&args[0]);
                let _ = writeln!(self.out, "  call void @ichor_rt_panic_str({{ ptr, i64 }} {})", v);
                true
            }
            "str_len" => {
                let (s, _) = self.emit_scalar_operand(&args[0]);
                let len = self.fresh();
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", len, s);
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &len, 8);
                }
                true
            }
            "str_ptr" => {
                let (s, _) = self.emit_scalar_operand(&args[0]);
                let p = self.fresh();
                let addr = self.fresh();
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", p, s);
                let _ = writeln!(self.out, "  {} = ptrtoint ptr {} to i64", addr, p);
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &addr, 8);
                }
                true
            }
            "str_from_raw" => {
                let (ptr_v, _) = self.emit_scalar_operand(&args[0]);
                let (len_v, _) = self.emit_scalar_operand(&args[1]);
                let p = self.fresh();
                let s0 = self.fresh();
                let s1 = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, ptr_v);
                let _ = writeln!(self.out, "  {} = insertvalue {{ ptr, i64 }} poison, ptr {}, 0", s0, p);
                let _ = writeln!(self.out, "  {} = insertvalue {{ ptr, i64 }} {}, i64 {}, 1", s1, s0, len_v);
                if let Some(d) = dest {
                    self.emit_store_local(d, "{ ptr, i64 }", &s1, 8);
                }
                true
            }
            "str_byte_at" => {
                let (s, _) = self.emit_scalar_operand(&args[0]);
                let idx_v = self.emit_offset_as_i64(&args[1]);
                let p = self.fresh();
                let len = self.fresh();
                let p_ok = self.fresh();
                let ge0 = self.fresh();
                let lt = self.fresh();
                let ok1 = self.fresh();
                let ok = self.fresh();
                let uid = self.next_reg;
                self.next_reg += 1;
                let ok_bb = format!("str_at_ok_{}", uid);
                let bad_bb = format!("str_at_bad_{}", uid);
                let done_bb = format!("str_at_done_{}", uid);
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", p, s);
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", len, s);
                let _ = writeln!(self.out, "  {} = icmp ne ptr {}, null", p_ok, p);
                let _ = writeln!(self.out, "  {} = icmp sge i64 {}, 0", ge0, idx_v);
                let _ = writeln!(self.out, "  {} = icmp slt i64 {}, {}", lt, idx_v, len);
                let _ = writeln!(self.out, "  {} = and i1 {}, {}", ok1, p_ok, ge0);
                let _ = writeln!(self.out, "  {} = and i1 {}, {}", ok, ok1, lt);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", ok, ok_bb, bad_bb);
                let _ = writeln!(self.out, "{}:", ok_bb);
                let gep = self.fresh();
                let b = self.fresh();
                let ext = self.fresh();
                let _ = writeln!(self.out, "  {} = getelementptr inbounds i8, ptr {}, i64 {}", gep, p, idx_v);
                let _ = writeln!(self.out, "  {} = load i8, ptr {}, align 1", b, gep);
                let _ = writeln!(self.out, "  {} = zext i8 {} to i64", ext, b);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", bad_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ {}, %{} ], [ -1, %{} ]",
                    res, ext, ok_bb, bad_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &res, 8);
                }
                true
            }
            "str_eq" => {
                let (a, _) = self.emit_scalar_operand(&args[0]);
                let (b, _) = self.emit_scalar_operand(&args[1]);
                let ap = self.fresh();
                let alen = self.fresh();
                let bp = self.fresh();
                let blen = self.fresh();
                let len_eq = self.fresh();
                let uid = self.next_reg;
                self.next_reg += 1;
                let chk_zero = format!("streq_z_{}", uid);
                let do_cmp = format!("streq_cmp_{}", uid);
                let false_bb = format!("streq_f_{}", uid);
                let true_bb = format!("streq_t_{}", uid);
                let done_bb = format!("streq_done_{}", uid);
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", ap, a);
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", alen, a);
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", bp, b);
                let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 1", blen, b);
                let _ = writeln!(self.out, "  {} = icmp eq i64 {}, {}", len_eq, alen, blen);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", len_eq, chk_zero, false_bb);
                let _ = writeln!(self.out, "{}:", chk_zero);
                let is_z = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp eq i64 {}, 0", is_z, alen);
                let _ = writeln!(self.out, "  br i1 {}, label %{}, label %{}", is_z, true_bb, do_cmp);
                let _ = writeln!(self.out, "{}:", do_cmp);
                let mc = self.fresh();
                let eq1 = self.fresh();
                let eq8 = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call i32 @memcmp(ptr noundef {}, ptr noundef {}, i64 noundef {})",
                    mc, ap, bp, alen
                );
                let _ = writeln!(self.out, "  {} = icmp eq i32 {}, 0", eq1, mc);
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", eq8, eq1);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", true_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", false_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i8 [ {}, %{} ], [ 1, %{} ], [ 0, %{} ]",
                    res, eq8, do_cmp, true_bb, false_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i8", &res, 1);
                }
                true
            }
            _ => false,
        }
    }

    fn emit_sync_atomic_intrinsic(
        &mut self,
        dest: Option<LocalId>,
        callee: &str,
        args: &[Operand],
    ) -> bool {
        fn const_ord(op: &Operand) -> Option<i64> {
            match op {
                Operand::ConstInt(v, _) => Some(*v),
                _ => None,
            }
        }
        fn rmw_ordering(ord: i64) -> &'static str {
            match ord {
                0 => "monotonic",
                1 => "acquire",
                2 => "release",
                3 => "acq_rel",
                _ => "seq_cst",
            }
        }
        fn load_ordering(ord: i64) -> &'static str {
            match ord {
                0 => "monotonic",
                1..=3 => "acquire",
                _ => "seq_cst",
            }
        }
        fn store_ordering(ord: i64) -> &'static str {
            match ord {
                0 => "monotonic",
                1..=3 => "release",
                _ => "seq_cst",
            }
        }
        fn cas_fail_ordering(succ: i64, fail: i64) -> &'static str {
            let f = load_ordering(fail);
            match succ {
                0 | 2 => "monotonic",
                1 | 3 => {
                    if f == "monotonic" {
                        "monotonic"
                    } else {
                        "acquire"
                    }
                }
                _ => f,
            }
        }

        // Map `std/sync/atomic.ichor` wrapper calls to their underlying `sync_atomic_*` op
        // when their signature matches `AtomicI64` (so callers of `atomic_*` with constant
        // orderings also emit native LLVM atomic instructions directly).
        let (norm_op, from_atomic_ref) = if callee.starts_with("sync_atomic_") {
            (callee, false)
        } else {
            let mapped = match callee {
                "atomic_load" => Some("sync_atomic_load"),
                "atomic_store" => Some("sync_atomic_store"),
                "atomic_fetch_add" => Some("sync_atomic_fetch_add"),
                "atomic_fetch_sub" => Some("sync_atomic_fetch_sub"),
                "atomic_swap" => Some("sync_atomic_swap"),
                "atomic_compare_exchange" => Some("sync_atomic_cas"),
                "atomic_fetch_and" => Some("sync_atomic_fetch_and"),
                "atomic_fetch_or" => Some("sync_atomic_fetch_or"),
                "atomic_fetch_xor" => Some("sync_atomic_fetch_xor"),
                "atomic_fence" => Some("sync_atomic_fence"),
                _ => None,
            };
            let Some(op) = mapped else {
                return false;
            };
            let Some((_, _, ptypes)) = self.fn_sigs.get(callee) else {
                return false;
            };
            if op == "sync_atomic_fence" {
                if ptypes.len() != 1 || ptypes[0] != Type::I64 {
                    return false;
                }
                (op, false)
            } else {
                let is_atomic_ref = matches!(
                    ptypes.first(),
                    Some(Type::Ref { mutable: false, inner })
                        if matches!(inner.as_ref(), Type::Struct(name) if name == "AtomicI64")
                );
                if !is_atomic_ref {
                    return false;
                }
                (op, true)
            }
        };

        let emit_handle = |this: &mut Self, op: &Operand| -> String {
            let (raw, _) = this.emit_scalar_operand(op);
            if from_atomic_ref {
                let h = this.fresh();
                let _ = writeln!(this.out, "  {} = load i64, ptr {}, align 8", h, raw);
                h
            } else {
                raw
            }
        };

        match norm_op {
            "sync_atomic_fence" if args.len() == 1 => {
                let Some(ord) = const_ord(&args[0]) else {
                    return false;
                };
                match ord {
                    0 => {} // memory_order_relaxed fence is a no-op in C11
                    1 => {
                        let _ = writeln!(self.out, "  fence acquire");
                    }
                    2 => {
                        let _ = writeln!(self.out, "  fence release");
                    }
                    3 => {
                        let _ = writeln!(self.out, "  fence acq_rel");
                    }
                    _ => {
                        let _ = writeln!(self.out, "  fence seq_cst");
                    }
                }
                true
            }
            "sync_atomic_load" if args.len() == 2 => {
                let Some(ord) = const_ord(&args[1]) else {
                    return false;
                };
                let ll_ord = load_ordering(ord);
                let h = emit_handle(self, &args[0]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let is_null = self.fresh();
                let ok_bb = format!("atom_ok_{}", uid);
                let null_bb = format!("atom_null_{}", uid);
                let done_bb = format!("atom_done_{}", uid);
                let _ = writeln!(self.out, "  {} = icmp eq i64 {}, 0", is_null, h);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
                    is_null, null_bb, ok_bb
                );
                let _ = writeln!(self.out, "{}:", ok_bb);
                let p = self.fresh();
                let v = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, h);
                let _ = writeln!(
                    self.out,
                    "  {} = load atomic i64, ptr {} {}, align 8",
                    v, p, ll_ord
                );
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", null_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ {}, %{} ], [ 0, %{} ]",
                    res, v, ok_bb, null_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &res, 8);
                }
                true
            }
            "sync_atomic_store" if args.len() == 3 => {
                let Some(ord) = const_ord(&args[2]) else {
                    return false;
                };
                let ll_ord = store_ordering(ord);
                let h = emit_handle(self, &args[0]);
                let (val, _) = self.emit_scalar_operand(&args[1]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let is_null = self.fresh();
                let ok_bb = format!("atom_ok_{}", uid);
                let done_bb = format!("atom_done_{}", uid);
                let _ = writeln!(self.out, "  {} = icmp eq i64 {}, 0", is_null, h);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
                    is_null, done_bb, ok_bb
                );
                let _ = writeln!(self.out, "{}:", ok_bb);
                let p = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, h);
                let _ = writeln!(
                    self.out,
                    "  store atomic i64 {}, ptr {} {}, align 8",
                    val, p, ll_ord
                );
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                true
            }
            "sync_atomic_fetch_add"
            | "sync_atomic_fetch_sub"
            | "sync_atomic_swap"
            | "sync_atomic_fetch_and"
            | "sync_atomic_fetch_or"
            | "sync_atomic_fetch_xor"
                if args.len() == 3 =>
            {
                let Some(ord) = const_ord(&args[2]) else {
                    return false;
                };
                let ll_ord = rmw_ordering(ord);
                let op_name = match norm_op {
                    "sync_atomic_fetch_add" => "add",
                    "sync_atomic_fetch_sub" => "sub",
                    "sync_atomic_swap" => "xchg",
                    "sync_atomic_fetch_and" => "and",
                    "sync_atomic_fetch_or" => "or",
                    "sync_atomic_fetch_xor" => "xor",
                    _ => unreachable!(),
                };
                let h = emit_handle(self, &args[0]);
                let (rhs, _) = self.emit_scalar_operand(&args[1]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let is_null = self.fresh();
                let ok_bb = format!("atom_ok_{}", uid);
                let null_bb = format!("atom_null_{}", uid);
                let done_bb = format!("atom_done_{}", uid);
                let _ = writeln!(self.out, "  {} = icmp eq i64 {}, 0", is_null, h);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
                    is_null, null_bb, ok_bb
                );
                let _ = writeln!(self.out, "{}:", ok_bb);
                let p = self.fresh();
                let prev = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, h);
                let _ = writeln!(
                    self.out,
                    "  {} = atomicrmw {} ptr {}, i64 {} {}, align 8",
                    prev, op_name, p, rhs, ll_ord
                );
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", null_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ {}, %{} ], [ 0, %{} ]",
                    res, prev, ok_bb, null_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &res, 8);
                }
                true
            }
            "sync_atomic_cas" if args.len() == 5 => {
                let (Some(succ), Some(fail)) = (const_ord(&args[3]), const_ord(&args[4])) else {
                    return false;
                };
                let succ_ord = rmw_ordering(succ);
                let fail_ord = cas_fail_ordering(succ, fail);
                let h = emit_handle(self, &args[0]);
                let (exp, _) = self.emit_scalar_operand(&args[1]);
                let (des, _) = self.emit_scalar_operand(&args[2]);
                let uid = self.next_reg;
                self.next_reg += 1;
                let is_null = self.fresh();
                let ok_bb = format!("atom_ok_{}", uid);
                let null_bb = format!("atom_null_{}", uid);
                let done_bb = format!("atom_done_{}", uid);
                let _ = writeln!(self.out, "  {} = icmp eq i64 {}, 0", is_null, h);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
                    is_null, null_bb, ok_bb
                );
                let _ = writeln!(self.out, "{}:", ok_bb);
                let p = self.fresh();
                let cx = self.fresh();
                let ok1 = self.fresh();
                let ok8 = self.fresh();
                let _ = writeln!(self.out, "  {} = inttoptr i64 {} to ptr", p, h);
                let _ = writeln!(
                    self.out,
                    "  {} = cmpxchg ptr {}, i64 {}, i64 {} {} {}, align 8",
                    cx, p, exp, des, succ_ord, fail_ord
                );
                let _ = writeln!(self.out, "  {} = extractvalue {{ i64, i1 }} {}, 1", ok1, cx);
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", ok8, ok1);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", null_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i8 [ {}, %{} ], [ 0, %{} ]",
                    res, ok8, ok_bb, null_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i8", &res, 1);
                }
                true
            }
            _ => false,
        }
    }

    fn emit_call(&mut self, dest: Option<LocalId>, callee: &str, args: &[Operand]) {
        if let Some(target_fn) = callee.strip_prefix("__ichor_fn_addr_") {
            if let Some(d) = dest {
                let addr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = ptrtoint ptr @ichor_fn_{} to i64",
                    addr, target_fn
                );
                self.emit_store_local(d, "i64", &addr, 8);
            }
            return;
        }

        if let Some(wname) = callee.strip_prefix("sync_scope_spawn_async::") {
            if args.len() == 2 {
                let frame_ty = Type::Struct(format!("__AsyncFrame_{}", wname));
                let (scope_h, _) = self.emit_scalar_operand(&args[0]);
                let l = self.layout(&frame_ty);
                let fbox = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call noalias ptr @malloc(i64 noundef {})",
                    fbox,
                    l.size.max(1)
                );
                let (aptr, _) = self.emit_aggregate_ptr(&args[1]);
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                    l.align, fbox, l.align, aptr, l.size
                );
                let poll_addr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = ptrtoint ptr @ichor_fn___poll_{} to i64",
                    poll_addr, wname
                );
                self.intrinsics.insert(
                    "declare void @ichor_sync_scope_spawn_poll(i64, i64, ptr)".to_string(),
                );
                let _ = writeln!(
                    self.out,
                    "  call void @ichor_sync_scope_spawn_poll(i64 {}, i64 {}, ptr {})",
                    scope_h, poll_addr, fbox
                );
            }
            return;
        }

        if let Some(wname) = callee.strip_prefix("sync_detached_spawn_async::") {
            if args.len() == 1 {
                let frame_ty = Type::Struct(format!("__AsyncFrame_{}", wname));
                let l = self.layout(&frame_ty);
                let fbox = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call noalias ptr @malloc(i64 noundef {})",
                    fbox,
                    l.size.max(1)
                );
                let (aptr, _) = self.emit_aggregate_ptr(&args[0]);
                let _ = writeln!(
                    self.out,
                    "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                    l.align, fbox, l.align, aptr, l.size
                );
                let poll_addr = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = ptrtoint ptr @ichor_fn___poll_{} to i64",
                    poll_addr, wname
                );
                self.intrinsics.insert(
                    "declare void @ichor_sync_detached_spawn_poll(i64, ptr)".to_string(),
                );
                let _ = writeln!(
                    self.out,
                    "  call void @ichor_sync_detached_spawn_poll(i64 {}, ptr {})",
                    poll_addr, fbox
                );
            }
            return;
        }

        if let Some(wname) = callee.strip_prefix("sync_scope_spawn_typed::") {
            if let Some((_, _, ptypes)) = self.fn_sigs.get(wname).cloned() {
                if ptypes.len() == 1 && args.len() == 2 {
                    let pty = &ptypes[0];
                    let (scope_h, _) = self.emit_scalar_operand(&args[0]);
                    let l = self.layout(pty);
                    let sbox = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = call noalias ptr @malloc(i64 noundef {})",
                        sbox,
                        l.size.max(1)
                    );
                    if is_aggregate(pty) && !matches!(pty, Type::Simd { .. }) {
                        let (aptr, _) = self.emit_aggregate_ptr(&args[1]);
                        let _ = writeln!(
                            self.out,
                            "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                            l.align, sbox, l.align, aptr, l.size
                        );
                    } else {
                        let (aval, _) = self.emit_value_operand(&args[1]);
                        let _ = writeln!(
                            self.out,
                            "  store {} {}, ptr {}, align {}",
                            llvm_type(pty),
                            aval,
                            sbox,
                            l.align
                        );
                    }
                    self.intrinsics.insert(
                        "declare void @ichor_sync_scope_spawn(i64, ptr, ptr)".to_string(),
                    );
                    let _ = writeln!(
                        self.out,
                        "  call void @ichor_sync_scope_spawn(i64 {}, ptr @__ichor_tramp_{}, ptr {})",
                        scope_h, wname, sbox
                    );
                } else if ptypes.len() > 1 && args.len() == 1 + ptypes.len() {
                    let (scope_h, _) = self.emit_scalar_operand(&args[0]);
                    let field_lls: Vec<String> = ptypes.iter().map(llvm_type).collect();
                    let pack_ty = format!("{{ {} }}", field_lls.join(", "));
                    let sz_ptr = self.fresh();
                    let sz_i64 = self.fresh();
                    let sbox = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = getelementptr {}, ptr null, i32 1",
                        sz_ptr, pack_ty
                    );
                    let _ = writeln!(
                        self.out,
                        "  {} = ptrtoint ptr {} to i64",
                        sz_i64, sz_ptr
                    );
                    let _ = writeln!(
                        self.out,
                        "  {} = call noalias ptr @malloc(i64 noundef {})",
                        sbox, sz_i64
                    );
                    for (idx, pty) in ptypes.iter().enumerate() {
                        let l = self.layout(pty);
                        let fptr = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {} = getelementptr inbounds {}, ptr {}, i32 0, i32 {}",
                            fptr, pack_ty, sbox, idx
                        );
                        if is_aggregate(pty) && !matches!(pty, Type::Simd { .. }) {
                            let (aptr, _) = self.emit_aggregate_ptr(&args[1 + idx]);
                            let _ = writeln!(
                                self.out,
                                "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                                l.align, fptr, l.align, aptr, l.size
                            );
                        } else {
                            let (aval, _) = self.emit_value_operand(&args[1 + idx]);
                            let _ = writeln!(
                                self.out,
                                "  store {} {}, ptr {}, align {}",
                                field_lls[idx],
                                aval,
                                fptr,
                                l.align
                            );
                        }
                    }
                    self.intrinsics.insert(
                        "declare void @ichor_sync_scope_spawn(i64, ptr, ptr)".to_string(),
                    );
                    let _ = writeln!(
                        self.out,
                        "  call void @ichor_sync_scope_spawn(i64 {}, ptr @__ichor_tramp_{}, ptr {})",
                        scope_h, wname, sbox
                    );
                }
            }
            return;
        }

        if let Some(wname) = callee.strip_prefix("sync_detached_spawn_typed::") {
            if args.len() == 1 {
                if let Some((_, _, ptypes)) = self.fn_sigs.get(wname).cloned() {
                    if let Some(pty) = ptypes.first() {
                        let l = self.layout(pty);
                        let dbox = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {} = call noalias ptr @malloc(i64 noundef {})",
                            dbox,
                            l.size.max(1)
                        );
                        if is_aggregate(pty) && !matches!(pty, Type::Simd { .. }) {
                            let (aptr, _) = self.emit_aggregate_ptr(&args[0]);
                            let _ = writeln!(
                                self.out,
                                "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                                l.align, dbox, l.align, aptr, l.size
                            );
                        } else {
                            let (aval, _) = self.emit_value_operand(&args[0]);
                            let _ = writeln!(
                                self.out,
                                "  store {} {}, ptr {}, align {}",
                                llvm_type(pty),
                                aval,
                                dbox,
                                l.align
                            );
                        }
                        self.intrinsics.insert(
                            "declare void @ichor_sync_thread_spawn_detached(ptr, ptr)".to_string(),
                        );
                        let _ = writeln!(
                            self.out,
                            "  call void @ichor_sync_thread_spawn_detached(ptr @__ichor_tramp_{}, ptr {})",
                            wname, dbox
                        );
                    }
                }
            }
            return;
        }

        if callee == "sync_chan_send_boxed" {
            if args.len() == 2 {
                let (chan_h, _) = self.emit_scalar_operand(&args[0]);
                let vty = self.infer_operand_type(&args[1]);
                let l = self.layout(&vty);
                let cbox = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call noalias ptr @malloc(i64 noundef {})",
                    cbox,
                    l.size.max(1)
                );
                let is_null = self.fresh();
                let uid = self.next_reg;
                self.next_reg += 1;
                let oom_bb = format!("cbox_oom_{}", uid);
                let send_bb = format!("cbox_send_{}", uid);
                let free_bb = format!("cbox_free_{}", uid);
                let done_bb = format!("cbox_done_{}", uid);
                let _ = writeln!(self.out, "  {} = icmp eq ptr {}, null", is_null, cbox);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
                    is_null, oom_bb, send_bb
                );
                let _ = writeln!(self.out, "{}:", oom_bb);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", send_bb);
                if is_aggregate(&vty) && !matches!(vty, Type::Simd { .. }) {
                    let (aptr, _) = self.emit_aggregate_ptr(&args[1]);
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr align {} {}, ptr align {} {}, i64 {}, i1 false)",
                        l.align, cbox, l.align, aptr, l.size
                    );
                } else {
                    let (aval, _) = self.emit_value_operand(&args[1]);
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        llvm_type(&vty),
                        aval,
                        cbox,
                        l.align
                    );
                }
                let cbox_i64 = self.fresh();
                let _ = writeln!(self.out, "  {} = ptrtoint ptr {} to i64", cbox_i64, cbox);
                self.intrinsics
                    .insert("declare i64 @ichor_sync_chan_send_boxed(i64, i64)".to_string());
                let send_rc = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = call i64 @ichor_sync_chan_send_boxed(i64 {}, i64 {})",
                    send_rc, chan_h, cbox_i64
                );
                let send_failed = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp ne i64 {}, 0", send_failed, send_rc);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
                    send_failed, free_bb, done_bb
                );
                let _ = writeln!(self.out, "{}:", free_bb);
                let _ = writeln!(self.out, "  call void @free(ptr noundef {})", cbox);
                let _ = writeln!(self.out, "  br label %{}", done_bb);
                let _ = writeln!(self.out, "{}:", done_bb);
                let res = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ -12, %{} ], [ {}, %{} ], [ {}, %{} ]",
                    res, oom_bb, send_rc, send_bb, send_rc, free_bb
                );
                if let Some(d) = dest {
                    self.emit_store_local(d, "i64", &res, 8);
                }
            }
            return;
        }

        if (callee.starts_with("mem_") || callee.starts_with("buf_"))
            && self.emit_mem_intrinsic(dest, callee, args)
        {
            return;
        }

        if self.emit_fast_arith_intrinsic(dest, callee, args) {
            return;
        }

        if self.emit_str_intrinsic(dest, callee, args) {
            return;
        }

        if callee == "assert" {
            self.used_helpers.insert("ichor_assert");
            let (v, _) = self.emit_scalar_operand(&args[0]);
            let _ = writeln!(self.out, "  call void @ichor_assert(i8 noundef {})", v);
            return;
        }
        if callee == "assert_eq" {
            self.used_helpers.insert("ichor_assert_eq");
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
            self.used_helpers.insert("ichor_panic");
            let _ = writeln!(self.out, "  call void @ichor_panic()");
            return;
        }

        // Built-in print intrinsics
        let builtin = match callee {
            "print_i64" => Some(("ichor_print_i64", "i64")),
            "println_i64" => Some(("ichor_println_i64", "i64")),
            "print_f64" => Some(("ichor_print_f64", "double")),
            "println_f64" => Some(("ichor_println_f64", "double")),
            "print_f32" => Some(("ichor_print_f32", "float")),
            "println_f32" => Some(("ichor_println_f32", "float")),
            "print_bool" => Some(("ichor_print_bool", "i8")),
            "println_bool" => Some(("ichor_println_bool", "i8")),
            _ => None,
        };
        if let Some((sym, arg_ll_ty)) = builtin {
            self.used_helpers.insert(sym);
            let (v, _) = self.emit_scalar_operand(&args[0]);
            let _ = writeln!(self.out, "  call void @{}({} noundef {})", sym, arg_ll_ty, v);
            return;
        }

        if (callee.starts_with("sync_atomic_") || callee.starts_with("atomic_"))
            && self.emit_sync_atomic_intrinsic(dest, callee, args)
        {
            return;
        }

        // C11 runtime bridge intrinsics (`sys_*`, `sync_*`, `task_rt_*`, `eco_*`)
        if callee.starts_with("sys_")
            || callee.starts_with("sync_")
            || callee.starts_with("task_rt_")
            || callee.starts_with("eco_")
        {
            let ret_ty = runtime_intrinsic_ret_type(callee);
            let param_tys: Vec<Type> = args
                .iter()
                .map(|a| self.infer_operand_type(a))
                .collect();
            let decl_params: Vec<String> = param_tys.iter().map(llvm_c_abi_param).collect();
            let c_sym = match callee {
                "sys_args_count" => "ichor_rt_argc".to_string(),
                "sys_arg_ptr" => "ichor_rt_argv_ptr".to_string(),
                "sys_arg_len" => "ichor_rt_argv_len".to_string(),
                "sys_last_errno" => "ichor_rt_last_errno".to_string(),
                "sys_open_bytes" => "ichor_rt_open".to_string(),
                "sys_unlink_bytes" => "ichor_rt_unlink".to_string(),
                "sys_close" => "ichor_rt_close".to_string(),
                "sys_file_size" => "ichor_rt_file_size".to_string(),
                "sys_read" => "ichor_rt_read".to_string(),
                "sys_write" => "ichor_rt_write".to_string(),
                _ => format!("ichor_{}", callee),
            };
            let sym = format!("@{}", c_sym);
            if !self.extern_sigs.contains_key(c_sym.as_str()) {
                self.intrinsics.insert(format!(
                    "declare {} {}({})",
                    llvm_c_abi_ret(&ret_ty),
                    sym,
                    decl_params.join(", ")
                ));
            }
            self.emit_c_abi_call(dest, &sym, args, &param_tys, &ret_ty);
            return;
        }

        // External FFI functions (`mir.extern_fns`)
        if let Some((eparams, eret)) = self.extern_sigs.get(callee).copied() {
            let sym = format!("@{}", callee);
            self.emit_c_abi_call(dest, &sym, args, eparams, eret);
            return;
        }

        let (_, ret_ty, param_tys) = self
            .fn_sigs
            .get(callee)
            .cloned()
            .expect("callee signature exists");
        let ret_is_agg = is_aggregate(ret_ty);
        let mut sret_staging: Option<(String, LocalId)> = None;

        let mut call_args = Vec::new();
        if ret_is_agg {
            let l = self.layout(ret_ty);
            let sret_ptr = if let Some(d) = dest {
                let needs_staging = self.addr_taken.get(d).copied().unwrap_or(false)
                    || args.iter().any(|a| mir_operand_references_local(a, d));
                if needs_staging {
                    let tmp = self.fresh();
                    let _ = writeln!(
                        self.out,
                        "  {} = alloca {}, align {}",
                        tmp,
                        llvm_type(ret_ty),
                        l.align
                    );
                    sret_staging = Some((tmp.clone(), d));
                    tmp
                } else {
                    format!("%_l{}", d)
                }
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
            if let Some((tmp_ptr, d)) = sret_staging {
                let l = self.layout(ret_ty);
                if matches!(ret_ty, Type::Simd { .. }) {
                    let v = self.fresh();
                    let ll = llvm_type(ret_ty);
                    let _ = writeln!(
                        self.out,
                        "  {} = load {}, ptr {}, align {}",
                        v, ll, tmp_ptr, l.align
                    );
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr %_l{}, align {}",
                        ll, v, d, l.align
                    );
                } else {
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memcpy.p0.p0.i64(ptr align {} %_l{}, ptr align {} {}, i64 {}, i1 false)",
                        l.align, d, l.align, tmp_ptr, l.size
                    );
                }
            }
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
                self.emit_store_local(d, &ll_ret, &r, l.align);
            }
        }
    }

    fn emit_scalar_rvalue(&mut self, dst_ty: &Type, rval: &Rvalue) -> Option<String> {
        match rval {
            Rvalue::Use(op) => {
                if *dst_ty == Type::Unit {
                    return Some("0".to_string());
                }
                let (val, _) = self.emit_scalar_operand(op);
                let ll_dst = llvm_type(dst_ty);
                if ll_dst == "ptr" && val == "0" {
                    Some("null".to_string())
                } else {
                    Some(val)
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
                        if let Type::Simd { elem, lanes } = &ty {
                            let elem_ll = llvm_type(elem);
                            let items: Vec<String> =
                                (0..*lanes).map(|_| format!("{} -1", elem_ll)).collect();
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
                };
                Some(res)
            }
            Rvalue::Binary(op, lhs, rhs) => {
                let (lv, lty) = self.emit_value_operand(lhs);
                let (rv, _) = self.emit_value_operand(rhs);
                Some(self.emit_binary_op(*op, &lty, &lv, &rv))
            }
            Rvalue::Ref { place, .. } => {
                let (p, _) = self.emit_place_ptr(place);
                Some(p)
            }
            Rvalue::Cast(op, target_ty) => {
                let (v, src_ty) = self.emit_scalar_operand(op);
                Some(self.emit_cast(&v, &src_ty, target_ty))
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
                Some(heap_ptr)
            }
            _ => None,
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
                    let ll_dst = llvm_type(dst_ty);
                    let store_val = if ll_dst == "ptr" && val == "0" {
                        "null"
                    } else {
                        val.as_str()
                    };
                    let l = self.layout(dst_ty);
                    let _ = writeln!(
                        self.out,
                        "  store {} {}, ptr {}, align {}",
                        ll_dst,
                        store_val,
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
                        if let Type::Simd { elem, lanes } = &ty {
                            let elem_ll = llvm_type(elem);
                            let items: Vec<String> =
                                (0..*lanes).map(|_| format!("{} -1", elem_ll)).collect();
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
                let elem_l = self.layout(elem_ty);
                let is_const_zero = match value {
                    Operand::ConstInt(0, _) | Operand::ConstBool(false) => true,
                    Operand::ConstFloat(f, _) => f.to_bits() == 0,
                    _ => false,
                };
                if is_const_zero && elem_l.size > 0 {
                    self.intrinsics.insert(
                        "declare void @llvm.memset.p0.i64(ptr nocapture writeonly, i8, i64, i1 immarg)"
                            .to_string(),
                    );
                    let total_bytes = (*len as u64).saturating_mul(elem_l.size as u64);
                    let _ = writeln!(
                        self.out,
                        "  call void @llvm.memset.p0.i64(ptr align {} {}, i8 0, i64 {}, i1 false)",
                        elem_l.align, dst_ptr, total_bytes
                    );
                    return;
                }

                let arr_ll = format!("[{} x {}]", len, llvm_type(elem_ty));
                let val_repr = if is_aggregate(elem_ty) && !matches!(elem_ty, Type::Simd { .. }) {
                    let (p, _) = self.emit_aggregate_ptr(value);
                    p
                } else {
                    let (v, _) = self.emit_value_operand(value);
                    v
                };

                let uid = self.next_reg;
                self.next_reg += 1;
                let loop_pre = format!("rep_pre_{}", uid);
                let loop_hdr = format!("rep_hdr_{}", uid);
                let loop_exit = format!("rep_exit_{}", uid);
                let cur = self.fresh();
                let next_i = self.fresh();
                let _ = writeln!(self.out, "  br label %{}", loop_pre);
                let _ = writeln!(self.out, "{}:", loop_pre);
                let _ = writeln!(self.out, "  br label %{}", loop_hdr);

                let _ = writeln!(self.out, "{}:", loop_hdr);
                let _ = writeln!(
                    self.out,
                    "  {} = phi i64 [ 0, %{} ], [ {}, %{} ]",
                    cur, loop_pre, next_i, loop_hdr
                );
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
                let _ = writeln!(self.out, "  {} = add nuw nsw i64 {}, 1", next_i, cur);
                let cmp = self.fresh();
                let _ = writeln!(self.out, "  {} = icmp ult i64 {}, {}", cmp, next_i, len);
                let _ = writeln!(
                    self.out,
                    "  br i1 {}, label %{}, label %{}",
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
                        BinaryOp::Ne => "une",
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
        // `str as *const u8` extracts the data pointer from `{ ptr, i64 }`
        if *src == Type::Str && is_pointer_type(dst) {
            let r = self.fresh();
            let _ = writeln!(self.out, "  {} = extractvalue {{ ptr, i64 }} {}, 0", r, val);
            return r;
        }
        // Opaque pointer <-> pointer conversion is a no-op in LLVM 18
        if is_pointer_type(src) && is_pointer_type(dst) {
            return val.to_string();
        }
        // Pointer -> integer (`ptrtoint`)
        if is_pointer_type(src) && (dst.is_integer() || *dst == Type::Char) {
            let r = self.fresh();
            let _ = writeln!(self.out, "  {} = ptrtoint ptr {} to {}", r, val, d_ll);
            return r;
        }
        // Integer -> pointer (`inttoptr`)
        if (src.is_integer() || *src == Type::Char) && is_pointer_type(dst) {
            let r = self.fresh();
            let _ = writeln!(self.out, "  {} = inttoptr {} {} to ptr", r, s_ll, val);
            return r;
        }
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
        if (src.is_integer() || *src == Type::Char) && (dst.is_integer() || *dst == Type::Char) {
            let sw = if *src == Type::Char { 32 } else { bit_width(src) };
            let dw = if *dst == Type::Char { 32 } else { bit_width(dst) };
            if sw == dw {
                return val.to_string();
            }
            let r = self.fresh();
            let op = if dw < sw {
                "trunc"
            } else if src.is_unsigned() || *src == Type::Char {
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
            Place::Static(name) => {
                let st_ty = self
                    .mir
                    .statics
                    .iter()
                    .find(|s| s.name == *name)
                    .map(|s| s.ty.clone())
                    .unwrap_or(Type::I64);
                (format!("@ichor_static_{}", name), st_ty)
            }
            Place::Deref(lid) => {
                let ptr_ty = self.func.locals[*lid].ty.clone();
                let inner_ty = match ptr_ty {
                    Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                        *inner
                    }
                    other => other,
                };
                if self.is_ssa_local(*lid) {
                    (self.read_ssa_local(*lid), inner_ty)
                } else {
                    let p = self.fresh();
                    let _ = writeln!(self.out, "  {} = load ptr, ptr %_l{}, align 8", p, lid);
                    (p, inner_ty)
                }
            }
            Place::Field {
                base,
                struct_name,
                field,
                through_ptr,
            } => {
                let base_ptr = if *through_ptr {
                    if let Place::Local(lid) = base.as_ref() {
                        if self.is_ssa_local(*lid) {
                            self.read_ssa_local(*lid)
                        } else {
                            let (bp, _) = self.emit_place_ptr(base);
                            let deref = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {} = load ptr, ptr {}, align 8",
                                deref, bp
                            );
                            deref
                        }
                    } else {
                        let (bp, _) = self.emit_place_ptr(base);
                        let deref = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {} = load ptr, ptr {}, align 8",
                            deref, bp
                        );
                        deref
                    }
                } else {
                    self.emit_place_ptr(base).0
                };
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
                let (base_ptr, base_ty) = if *through_ptr {
                    if let Place::Local(lid) = base.as_ref() {
                        if self.is_ssa_local(*lid) {
                            (
                                self.read_ssa_local(*lid),
                                self.func.locals[*lid].ty.clone(),
                            )
                        } else {
                            let (bp, bty) = self.emit_place_ptr(base);
                            let deref = self.fresh();
                            let _ = writeln!(
                                self.out,
                                "  {} = load ptr, ptr {}, align 8",
                                deref, bp
                            );
                            (deref, bty)
                        }
                    } else {
                        let (bp, bty) = self.emit_place_ptr(base);
                        let deref = self.fresh();
                        let _ = writeln!(
                            self.out,
                            "  {} = load ptr, ptr {}, align 8",
                            deref, bp
                        );
                        (deref, bty)
                    }
                } else {
                    self.emit_place_ptr(base)
                };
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
                    Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)) => {
                        "zeroinitializer".to_string()
                    }
                    Type::Ref { .. } | Type::RawPtr { .. } | Type::Box(_) | Type::FnPtr { .. } => {
                        if *v == 0 {
                            "null".to_string()
                        } else {
                            format!("inttoptr (i64 {} to ptr)", v)
                        }
                    }
                    _ => format!("{}", v),
                };
                (s, ty.clone())
            }
            Operand::ConstFloat(f, ty) => (format_llvm_float(*f, ty), ty.clone()),
            Operand::ConstBool(b) => ((if *b { "1" } else { "0" }).to_string(), Type::Bool),
            Operand::ConstCStr(s) => {
                let id = *self.next_str_id;
                *self.next_str_id += 1;
                let sym = format!("@.cstr.{}", id);
                let bytes = s.as_bytes();
                let esc = format_llvm_bytes(bytes);
                self.str_globals.push(format!(
                    "{} = private unnamed_addr constant [{} x i8] c\"{}\\00\", align 1",
                    sym,
                    bytes.len() + 1,
                    esc
                ));
                (
                    sym,
                    Type::RawPtr {
                        mutable: false,
                        inner: Box::new(Type::U8),
                    },
                )
            }
            Operand::ConstStr(s) => {
                let id = *self.next_str_id;
                *self.next_str_id += 1;
                let sym = format!("@.str.{}", id);
                let bytes = s.as_bytes();
                let esc = format_llvm_bytes(bytes);
                self.str_globals.push(format!(
                    "{} = private unnamed_addr constant [{} x i8] c\"{}\\00\", align 1",
                    sym,
                    bytes.len() + 1,
                    esc
                ));
                (format!("{{ ptr {}, i64 {} }}", sym, bytes.len()), Type::Str)
            }
            Operand::FnAddr(name) => (
                format!("@ichor_fn_{}", name),
                Type::FnPtr {
                    params: Vec::new(),
                    ret: Box::new(Type::Unit),
                    effects: Vec::new(),
                    is_unsafe: false,
                    is_extern: false,
                },
            ),
            Operand::Unit => ("0".to_string(), Type::Unit),
            Operand::Copy(place) => {
                if let Place::Local(lid) = place {
                    if self.is_ssa_local(*lid) {
                        let ty = self.func.locals[*lid].ty.clone();
                        return (self.read_ssa_local(*lid), ty);
                    }
                }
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
                if self.is_ssa_local(*lid) {
                    return (self.read_ssa_local(*lid), ty);
                }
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
/// across one or more parallel CGUs and invoking the host `clang` driver with static
/// target-cpu / target-feature flags, optional ThinLTO, and optional PGO flags.
#[allow(clippy::too_many_arguments)]
pub fn compile_via_llvm(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    lto: LtoMode,
    pgo: &PgoMode,
    target: &TargetConfig,
    resolved_linker: &crate::linker::ResolvedLinker,
    codegen_units: Option<usize>,
    thinlto_cache_dir: Option<&Path>,
) -> Result<(u128, u128), Diagnostic> {
    compile_via_llvm_with_link_options(
        mir,
        output_path,
        opt_level,
        overflow_checks,
        lto,
        pgo,
        target,
        resolved_linker,
        codegen_units,
        thinlto_cache_dir,
        &crate::LinkOptions::default(),
        crate::SanitizerMode::None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn compile_via_llvm_with_link_options(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    lto: LtoMode,
    pgo: &PgoMode,
    target: &TargetConfig,
    resolved_linker: &crate::linker::ResolvedLinker,
    codegen_units: Option<usize>,
    thinlto_cache_dir: Option<&Path>,
    link_options: &crate::LinkOptions,
    sanitizer: crate::SanitizerMode,
) -> Result<(u128, u128), Diagnostic> {
    let codegen_start = std::time::Instant::now();

    // Validate static target-feature flags upfront before spawning parallel CGU work.
    let mut parsed_feature_flags: Vec<String> = Vec::with_capacity(target.target_features.len());
    for raw in &target.target_features {
        match parse_target_feature(raw) {
            Ok((enabled, _, clang_name)) => {
                if !clang_name.is_empty() {
                    if enabled {
                        parsed_feature_flags.push(format!("-m{}", clang_name));
                    } else {
                        parsed_feature_flags.push(format!("-mno-{}", clang_name));
                    }
                }
            }
            Err(msg) => {
                return Err(Diagnostic::error("E0413", msg, Span::dummy()));
            }
        }
    }

    let ir_cgus = generate_llvm_ir_cgus(mir, target, overflow_checks, codegen_units);

    let opt_flag = match opt_level {
        0 => "-O0",
        1 => "-O1",
        2 => "-O2",
        _ => "-O3",
    };

    let has_multiversion = mir.functions.iter().any(|f| f.multiversion.is_some());
    let march_flag: Option<String> = if let Some(cpu) = &target.target_cpu {
        Some(crate::host_target_cpu_flag(cpu))
    } else if opt_level >= 3 && !has_multiversion && target.target_features.is_empty() {
        Some(crate::host_target_cpu_flag("native"))
    } else {
        None
    };

    // Determine required C11 runtime bridge slices
    let slices = crate::c_runtime_cache::RuntimeSlices::from_mir_for_llvm(mir);
    let rt_cache_dir = crate::c_runtime_cache::default_c_runtime_cache_dir();

    let mut temp_guard = crate::cgu::TempFileGuard::new();
    let mut cgu_paths: Vec<(std::path::PathBuf, std::path::PathBuf)> =
        Vec::with_capacity(ir_cgus.len());
    for idx in 0..ir_cgus.len() {
        let ll_path = temp_guard.track(crate::cgu::unique_temp_path(
            output_path,
            &format!("cgu{}.ll", idx),
        ));
        let o_path = temp_guard.track(crate::cgu::unique_temp_path(
            output_path,
            &format!("cgu{}.o", idx),
        ));
        cgu_paths.push((ll_path, o_path));
    }

    // Compile all N `.ll` CGUs (and optional cached C11 runtime bridge + cached eco static lib) in parallel.
    type LlvmCompileResults = (
        Vec<Result<(), Diagnostic>>,
        Result<Option<std::path::PathBuf>, Diagnostic>,
        Result<Option<std::path::PathBuf>, Diagnostic>,
    );
    let (cgu_results, rt_result, eco_result): LlvmCompileResults =
        std::thread::scope(|s| {
            let march_ref = march_flag.as_deref();
            let feat_ref = &parsed_feature_flags;

            let cgu_handles: Vec<_> = ir_cgus
                .iter()
                .zip(cgu_paths.iter())
                .map(|(ll_ir, (ll_path, o_path))| {
                    s.spawn(move || {
                        std::fs::write(ll_path, ll_ir).map_err(|e| {
                            Diagnostic::error(
                                "E0410",
                                format!("failed to write temporary LLVM IR file: {}", e),
                                Span::dummy(),
                            )
                        })?;

                        let mut compile_cmd = Command::new("clang");
                        compile_cmd.arg("-Wno-override-module").arg(opt_flag);
                        if let Some(m) = march_ref {
                            compile_cmd.arg(m);
                        }
                        for f in feat_ref {
                            compile_cmd.arg(f);
                        }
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
                                compile_cmd
                                    .arg(format!("-fprofile-generate={}", dir.display()));
                            }
                            PgoMode::Use(path) => {
                                compile_cmd.arg(format!("-fprofile-use={}", path.display()));
                            }
                        }

                        let compile_status =
                            compile_cmd.arg("-c").arg("-o").arg(o_path).arg(ll_path).output();
                        let _ = std::fs::remove_file(ll_path);

                        match compile_status {
                            Ok(out) if out.status.success() => Ok(()),
                            Ok(out) => Err(Diagnostic::error(
                                "E0411",
                                format!(
                                    "LLVM backend compilation failed (clang): {}",
                                    String::from_utf8_lossy(&out.stderr)
                                ),
                                Span::dummy(),
                            )),
                            Err(e) => Err(Diagnostic::error(
                                "E0412",
                                format!("failed to invoke `clang` for LLVM IR backend: {}", e),
                                Span::dummy(),
                            )),
                        }
                    })
                })
                .collect();

            let rt_handle = if slices.any() {
                let cache_dir_ref = &rt_cache_dir;
                Some(s.spawn(move || {
                    crate::c_runtime_cache::ensure_cached_c_runtime_in_dir(
                        slices,
                        "clang",
                        opt_level,
                        lto,
                        target,
                        crate::SanitizerMode::None,
                        cache_dir_ref,
                    )
                    .map(Some)
                }))
            } else {
                None
            };

            let eco_handle = if slices.needs_eco {
                let eco_platform = resolved_linker.platform;
                Some(s.spawn(move || {
                    crate::ecosystem_runtime_c::ensure_eco_runtime_static_lib(
                        Some("clang"),
                        opt_level,
                        target,
                        sanitizer,
                        eco_platform,
                    )
                    .map(Some)
                }))
            } else {
                None
            };

            let cgu_res: Vec<Result<(), Diagnostic>> = cgu_handles
                .into_iter()
                .map(|h| h.join().expect("LLVM CGU compile thread panicked"))
                .collect();
            let rt_res = match rt_handle {
                Some(h) => h.join().expect("LLVM runtime bridge thread panicked"),
                None => Ok(None),
            };
            let eco_res = match eco_handle {
                Some(h) => h.join().expect("LLVM eco runtime cache thread panicked"),
                None => Ok(None),
            };
            (cgu_res, rt_res, eco_res)
        });

    for res in cgu_results {
        res?;
    }
    let cached_rt_obj = rt_result?;
    let cached_eco_lib = eco_result?;

    let codegen_us = codegen_start.elapsed().as_micros();

    let link_start = std::time::Instant::now();
    let link_driver = if lto == LtoMode::None && !matches!(pgo, PgoMode::Generate(_)) {
        crate::linker::find_link_driver(resolved_linker)
    } else {
        "clang"
    };
    let link_threads = crate::linker::default_link_threads();
    let link_args = resolved_linker.build_driver_link_args(link_driver, link_threads);
    let mut link_cmd = Command::new(link_driver);
    if lto == LtoMode::Thin {
        link_cmd.arg("-flto=thin");
        let default_cache = std::env::temp_dir().join("ichor-thinlto-cache");
        let effective_cache = thinlto_cache_dir.unwrap_or(default_cache.as_path());
        let _ = std::fs::create_dir_all(effective_cache);
        for arg in resolved_linker.build_thinlto_link_args(link_threads, Some(effective_cache)) {
            link_cmd.arg(arg);
        }
    }
    if let PgoMode::Generate(dir) = pgo {
        link_cmd.arg(format!("-fprofile-generate={}", dir.display()));
    }
    for arg in &link_args {
        link_cmd.arg(arg);
    }
    for (_, o_path) in &cgu_paths {
        link_cmd.arg(o_path);
    }
    if let Some(ref rt_o) = cached_rt_obj {
        link_cmd.arg(rt_o);
    }
    if let Some(ref eco_lib) = cached_eco_lib {
        link_cmd.arg(eco_lib);
    }
    if (slices.needs_sync
        || slices.needs_rt
        || slices.needs_eco
        || sanitizer == crate::SanitizerMode::Thread)
        && resolved_linker.platform != crate::linker::TargetPlatform::Windows
    {
        link_cmd.arg("-pthread");
    }
    let mut has_lm = false;
    if slices.needs_eco {
        for flag in resolved_linker.build_eco_link_args() {
            if flag == "-lm" {
                has_lm = true;
            }
            link_cmd.arg(flag);
        }
    }
    for flag in sanitizer.link_flags() {
        link_cmd.arg(flag);
    }
    link_options.apply_to_command(&mut link_cmd);
    if !has_lm && resolved_linker.platform != crate::linker::TargetPlatform::Windows {
        link_cmd.arg("-lm");
    }
    let link_status = link_cmd.arg("-o").arg(output_path).output();
    let link_us = link_start.elapsed().as_micros();
    drop(temp_guard);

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

#[cfg(test)]
mod tests {
    use super::*;

    fn make_mir_with_calls_and_mv() -> MirProgram {
        let mut functions = Vec::new();

        // Create 4 helper functions calling each other + 1 multiversion function + main
        for i in 0..4 {
            let mut stmts = Vec::new();
            if i + 1 < 4 {
                stmts.push(MirStmt::Call {
                    dest: Some(0),
                    callee: format!("helper_{}", i + 1),
                    args: vec![Operand::Copy(Place::Local(1))],
                });
            } else {
                stmts.push(MirStmt::Call {
                    dest: Some(0),
                    callee: "mv_kernel".to_string(),
                    args: vec![Operand::Copy(Place::Local(1))],
                });
            }
            functions.push(MirFunction {
                name: format!("helper_{}", i),
                params: vec![1],
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![
                    LocalDecl {
                        id: 0,
                        name: "_ret".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 1,
                        name: "x".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts,
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            });
        }

        // Multiversion function
        functions.push(MirFunction {
            name: "mv_kernel".to_string(),
            params: vec![1],
            return_type: Type::I64,
            multiversion: Some(vec!["avx2".to_string(), "sse4_2".to_string()]),
            fast_math: false,
            locals: vec![
                LocalDecl {
                    id: 0,
                    name: "_ret".to_string(),
                    ty: Type::I64,
                    alias: AliasMeta::default(),
                },
                LocalDecl {
                    id: 1,
                    name: "x".to_string(),
                    ty: Type::I64,
                    alias: AliasMeta::default(),
                },
            ],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Assign(
                    Place::Local(0),
                    Rvalue::Use(Operand::Copy(Place::Local(1))),
                )],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        });

        // main function
        functions.push(MirFunction {
            name: "main".to_string(),
            params: Vec::new(),
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![LocalDecl {
                id: 0,
                name: "_ret".to_string(),
                ty: Type::I64,
                alias: AliasMeta::default(),
            }],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(0),
                    callee: "helper_0".to_string(),
                    args: vec![Operand::ConstInt(42, Type::I64)],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        });

        MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: vec![MirStatic {
                name: "COUNTER".to_string(),
                mutable: true,
                ty: Type::I64,
                init_int: 7,
                init_float: 0.0,
                init_bool: false,
            }],
            functions,
        }
    }

    #[test]
    fn parallel_llvm_ir_cgus_emit_cross_cgu_decls_and_cgu0_globals() {
        let mir = make_mir_with_calls_and_mv();
        let cgus = generate_llvm_ir_cgus(&mir, &TargetConfig::default(), false, Some(3));
        assert_eq!(cgus.len(), 3);

        // CGU 0 defines @main, @ichor_cpu_features, @ichor_mv_ptr_mv_kernel,
        // @ichor_init_cpu_features, @llvm.global_ctors, and @ichor_static_COUNTER with external visibility.
        let cgu0 = &cgus[0];
        assert!(cgu0.contains("define i32 @main(") || cgu0.contains("define i32 @main()"));
        assert!(cgu0.contains("@ichor_cpu_features = global i32 0, align 4"));
        assert!(cgu0.contains("@ichor_mv_ptr_mv_kernel = global ptr @ichor_fn_mv_kernel.baseline"));
        assert!(cgu0.contains("define void @ichor_init_cpu_features() nounwind"));
        assert!(cgu0.contains("@llvm.global_ctors = appending global"));
        assert!(cgu0.contains("@ichor_static_COUNTER = global i64 7, align 8"));

        // Non-zero CGUs must NOT define @main, @llvm.global_ctors, or @ichor_init_cpu_features,
        // and must reference globals via `external global`.
        for (idx, ir) in cgus.iter().enumerate().skip(1) {
            assert!(
                !ir.contains("define i32 @main"),
                "CGU {} must not define @main",
                idx
            );
            assert!(
                !ir.contains("@llvm.global_ctors"),
                "CGU {} must not define @llvm.global_ctors",
                idx
            );
            assert!(
                !ir.contains("define void @ichor_init_cpu_features"),
                "CGU {} must not define @ichor_init_cpu_features",
                idx
            );
            assert!(
                ir.contains("@ichor_cpu_features = external global i32, align 4"),
                "CGU {} must declare @ichor_cpu_features as external global",
                idx
            );
            assert!(
                ir.contains("@ichor_static_COUNTER = external global i64, align 8"),
                "CGU {} must declare @ichor_static_COUNTER as external global",
                idx
            );
            assert!(
                !ir.contains("!llvm.loop") && !ir.contains("llvm.loop.vectorize.enable"),
                "CGU {} must not emit hardcoded loop vectorize metadata",
                idx
            );
        }

        // Multiversion clones must remain in the exact same CGU as their dispatcher.
        let mv_cgu_count = cgus
            .iter()
            .filter(|ir| ir.contains("define noundef i64 @ichor_fn_mv_kernel("))
            .count();
        assert_eq!(mv_cgu_count, 1);
        for ir in &cgus {
            if ir.contains("define noundef i64 @ichor_fn_mv_kernel(") {
                assert!(ir.contains("@ichor_fn_mv_kernel.baseline("));
                assert!(ir.contains("@ichor_fn_mv_kernel.sse4_2("));
                assert!(ir.contains("@ichor_fn_mv_kernel.avx2("));
            }
        }

        // At least one cross-CGU `declare` for a user function should be emitted.
        assert!(
            cgus.iter().any(|ir| ir.contains("declare noundef i64 @ichor_fn_")),
            "expected cross-CGU user function declare statements"
        );
    }

    #[test]
    fn compile_via_llvm_multi_cgu_links_and_runs_multiversion_program() {
        let mir = make_mir_with_calls_and_mv();
        let resolved = crate::linker::resolve_linker(None).expect("resolve host linker");
        let out_bin = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_llvm_multi_cgu_bin"),
            "exe",
        );

        let result = compile_via_llvm(
            &mir,
            &out_bin,
            2,
            false,
            LtoMode::None,
            &PgoMode::None,
            &TargetConfig::default(),
            &resolved,
            Some(3),
            None,
        );
        assert!(result.is_ok(), "multi-CGU LLVM compile failed: {:?}", result.err());
        let status = crate::command_status(&mut Command::new(&out_bin))
            .expect("run multi-CGU LLVM executable");
        assert_eq!(status.code(), Some(42));
        let _ = std::fs::remove_file(&out_bin);
    }

    fn make_sys_sync_mir() -> MirProgram {
        MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![MirFunction {
                name: "main".to_string(),
                params: Vec::new(),
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![
                    LocalDecl {
                        id: 0,
                        name: "_ret".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 1,
                        name: "ts".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 2,
                        name: "cpus".to_string(),
                        ty: Type::I64,
                        alias: AliasMeta::default(),
                    },
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Call {
                            dest: Some(1),
                            callee: "sys_monotonic_ns".to_string(),
                            args: Vec::new(),
                        },
                        MirStmt::Call {
                            dest: Some(2),
                            callee: "sync_hw_concurrency".to_string(),
                            args: Vec::new(),
                        },
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Use(Operand::ConstInt(0, Type::I64)),
                        ),
                    ],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            }],
        }
    }

    #[test]
    fn compile_via_llvm_reuses_cached_c_runtime_and_handles_thinlto() {
        let mir = make_sys_sync_mir();
        let slices = crate::c_runtime_cache::RuntimeSlices::from_mir_for_llvm(&mir);
        assert!(slices.needs_sys);
        assert!(slices.needs_sync);
        assert!(slices.needs_rt);

        let target = TargetConfig::default();
        let resolved = crate::linker::resolve_linker(None).expect("resolve host linker");
        let cache_dir = crate::c_runtime_cache::default_c_runtime_cache_dir();

        // First non-LTO compile populates (or hits) the shared C11 runtime cache.
        let out_none_1 = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_llvm_rt_cache_none_1"),
            "exe",
        );
        let res1 = compile_via_llvm(
            &mir,
            &out_none_1,
            3,
            false,
            LtoMode::None,
            &PgoMode::None,
            &target,
            &resolved,
            None,
            None,
        );
        assert!(res1.is_ok(), "LLVM LtoMode::None compile 1 failed: {:?}", res1.err());
        let status1 = crate::command_status(&mut Command::new(&out_none_1))
            .expect("run LLVM LtoMode::None executable 1");
        assert_eq!(status1.code(), Some(0));
        let _ = std::fs::remove_file(&out_none_1);

        let rt_src = slices.build_runtime_source();
        let key_none = crate::c_runtime_cache::compute_runtime_cache_key(
            &rt_src,
            "clang",
            3,
            LtoMode::None,
            &target,
            crate::SanitizerMode::None,
            slices.needs_sync,
        );
        let cached_none_obj = cache_dir.join(format!("ichor_rt_{}.o", key_none));
        assert!(cached_none_obj.exists(), "expected cached LtoMode::None runtime object");
        let mtime1 = std::fs::metadata(&cached_none_obj).unwrap().modified().unwrap();

        // Second non-LTO compile must hit the cache (mtime unchanged).
        let out_none_2 = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_llvm_rt_cache_none_2"),
            "exe",
        );
        let res2 = compile_via_llvm(
            &mir,
            &out_none_2,
            3,
            false,
            LtoMode::None,
            &PgoMode::None,
            &target,
            &resolved,
            None,
            None,
        );
        assert!(res2.is_ok(), "LLVM LtoMode::None compile 2 failed: {:?}", res2.err());
        let mtime2 = std::fs::metadata(&cached_none_obj).unwrap().modified().unwrap();
        assert_eq!(mtime1, mtime2, "warm LLVM build must reuse cached C11 runtime object");
        let status2 = crate::command_status(&mut Command::new(&out_none_2))
            .expect("run LLVM LtoMode::None executable 2");
        assert_eq!(status2.code(), Some(0));
        let _ = std::fs::remove_file(&out_none_2);

        // ThinLTO compile must use a distinct cache key and link cleanly without colliding.
        let key_thin = crate::c_runtime_cache::compute_runtime_cache_key(
            &rt_src,
            "clang",
            3,
            LtoMode::Thin,
            &target,
            crate::SanitizerMode::None,
            slices.needs_sync,
        );
        assert_ne!(key_none, key_thin);

        let out_thin = crate::cgu::unique_temp_path(
            &std::env::temp_dir().join("ichor_llvm_rt_cache_thin"),
            "exe",
        );
        let res_thin = compile_via_llvm(
            &mir,
            &out_thin,
            3,
            false,
            LtoMode::Thin,
            &PgoMode::None,
            &target,
            &resolved,
            None,
            None,
        );
        assert!(res_thin.is_ok(), "LLVM LtoMode::Thin compile failed: {:?}", res_thin.err());
        let cached_thin_obj = cache_dir.join(format!("ichor_rt_{}.o", key_thin));
        assert!(cached_thin_obj.exists(), "expected cached LtoMode::Thin runtime object");
        let status_thin = crate::command_status(&mut Command::new(&out_thin))
            .expect("run LLVM LtoMode::Thin executable");
        assert_eq!(status_thin.code(), Some(0));
        let _ = std::fs::remove_file(&out_thin);
    }

    #[test]
    fn llvm_ir_target_triple_datalayout_and_multiversion_are_portable_across_linux_and_macos() {
        let mir = make_mir_with_calls_and_mv();
        let target = TargetConfig::default();

        // Linux x86_64: ELF datalayout + x86_64 triple + cpuid dispatch
        let ir_linux_x64 = generate_llvm_ir_for_target(&mir, &target, false, "x86_64", "linux");
        assert!(ir_linux_x64.contains("target triple = \"x86_64-pc-linux-gnu\""));
        assert!(ir_linux_x64.contains("target datalayout = \"e-m:e-"));
        assert!(ir_linux_x64.contains("asm \"cpuid\""));
        assert!(ir_linux_x64.contains("\"target-cpu\"=\"x86-64\""));

        // macOS x86_64: Mach-O datalayout (m:o) + x86_64-apple-darwin + cpuid dispatch
        let ir_macos_x64 = generate_llvm_ir_for_target(&mir, &target, false, "x86_64", "macos");
        assert!(ir_macos_x64.contains("target triple = \"x86_64-apple-darwin\""));
        assert!(ir_macos_x64.contains("target datalayout = \"e-m:o-"));
        assert!(ir_macos_x64.contains("asm \"cpuid\""));

        // Linux aarch64: ELF aarch64 datalayout + no x86 cpuid/xgetbv/x86-64 attributes
        let ir_linux_arm64 = generate_llvm_ir_for_target(&mir, &target, false, "aarch64", "linux");
        assert!(ir_linux_arm64.contains("target triple = \"aarch64-unknown-linux-gnu\""));
        assert!(ir_linux_arm64.contains("target datalayout = \"e-m:e-i8:8:32-i16:16:32-i64:64-i128:128-n32:64-S128\""));
        assert!(!ir_linux_arm64.contains("asm \"cpuid\""));
        assert!(!ir_linux_arm64.contains("asm \"xgetbv\""));
        assert!(!ir_linux_arm64.contains("\"target-cpu\"=\"x86-64\""));
        assert!(ir_linux_arm64.contains("store ptr @ichor_fn_mv_kernel.baseline, ptr @ichor_mv_ptr_mv_kernel"));

        // macOS aarch64 (Apple Silicon): Mach-O aarch64 datalayout + no x86 cpuid/xgetbv
        let ir_macos_arm64 = generate_llvm_ir_for_target(&mir, &target, false, "aarch64", "macos");
        assert!(ir_macos_arm64.contains("target triple = \"aarch64-apple-darwin\""));
        assert!(ir_macos_arm64.contains("target datalayout = \"e-m:o-i64:64-i128:128-n32:64-S128\""));
        assert!(!ir_macos_arm64.contains("asm \"cpuid\""));
        assert!(!ir_macos_arm64.contains("asm \"xgetbv\""));
        assert!(!ir_macos_arm64.contains("\"target-cpu\"=\"x86-64\""));
        assert!(ir_macos_arm64.contains("store ptr @ichor_fn_mv_kernel.baseline, ptr @ichor_mv_ptr_mv_kernel"));
    }

    #[test]
    fn llvm_ir_stages_sret_for_aliased_direct_and_indirect_calls_only() {
        let s_ty = Type::Struct("Pair".to_string());
        let ref_s_ty = Type::Ref {
            mutable: false,
            inner: Box::new(s_ty.clone()),
        };
        let fn_val_ty = Type::FnPtr {
            params: vec![s_ty.clone()],
            ret: Box::new(s_ty.clone()),
            effects: Vec::new(),
            is_unsafe: false,
            is_extern: false,
        };

        let mut layouts = HashMap::new();
        layouts.insert(
            "Pair".to_string(),
            StructLayout {
                name: "Pair".to_string(),
                repr: ichor_ast::ReprKind::default(),
                explicit_align: None,
                layout_soa: false,
                size: 16,
                align: 8,
                padding_bytes: 0,
                fields: vec![
                    FieldLayout {
                        name: "a".to_string(),
                        ty: Type::I64,
                        offset: 0,
                        size: 8,
                        align: 8,
                    },
                    FieldLayout {
                        name: "b".to_string(),
                        ty: Type::I64,
                        offset: 8,
                        size: 8,
                        align: 8,
                    },
                ],
            },
        );
        let structs = vec![StructInfo {
            name: "Pair".to_string(),
            attrs: Default::default(),
            fields: vec![
                ("a".to_string(), Type::I64),
                ("b".to_string(), Type::I64),
            ],
            field_spans: HashMap::new(),
            span: Default::default(),
        }];

        let mk_local = |id: usize, name: &str, ty: Type| LocalDecl {
            id,
            name: name.to_string(),
            ty,
            alias: AliasMeta::default(),
        };

        let callee_ref = MirFunction {
            name: "rev_ref".to_string(),
            params: vec![0],
            return_type: s_ty.clone(),
            multiversion: None,
            fast_math: false,
            locals: vec![
                mk_local(0, "p", ref_s_ty.clone()),
                mk_local(1, "out", s_ty.clone()),
            ],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: Vec::new(),
                terminator: Terminator::Return(Some(Operand::Move(1))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };

        let callee_val = MirFunction {
            name: "rev_val".to_string(),
            params: vec![0],
            return_type: s_ty.clone(),
            multiversion: None,
            fast_math: false,
            locals: vec![mk_local(0, "s", s_ty.clone())],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: Vec::new(),
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };

        // 1. Address-taken direct call: x = rev_ref(&x)
        let caller_addr_taken = MirFunction {
            name: "caller_addr_taken".to_string(),
            params: vec![0],
            return_type: s_ty.clone(),
            multiversion: None,
            fast_math: false,
            locals: vec![
                mk_local(0, "x", s_ty.clone()),
                mk_local(1, "p", ref_s_ty),
            ],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Ref {
                            mutable: false,
                            place: Place::Local(0),
                        },
                    ),
                    MirStmt::Call {
                        dest: Some(0),
                        callee: "rev_ref".to_string(),
                        args: vec![Operand::Copy(Place::Local(1))],
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };

        // 2. By-value self-argument direct & indirect calls
        let caller_self_val = MirFunction {
            name: "caller_self_val".to_string(),
            params: vec![0, 1],
            return_type: s_ty.clone(),
            multiversion: None,
            fast_math: false,
            locals: vec![
                mk_local(0, "x", s_ty.clone()),
                mk_local(1, "fp", fn_val_ty),
            ],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Call {
                        dest: Some(0),
                        callee: "rev_val".to_string(),
                        args: vec![Operand::Move(0)],
                    },
                    MirStmt::CallIndirect {
                        dest: Some(0),
                        callee: Operand::Copy(Place::Local(1)),
                        args: vec![Operand::Move(0)],
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };

        // 3. Non-aliasing direct call: dst = rev_val(src)
        let caller_non_aliasing = MirFunction {
            name: "caller_non_aliasing".to_string(),
            params: vec![0],
            return_type: s_ty.clone(),
            multiversion: None,
            fast_math: false,
            locals: vec![
                mk_local(0, "src", s_ty.clone()),
                mk_local(1, "dst", s_ty.clone()),
            ],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(1),
                    callee: "rev_val".to_string(),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Move(1))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };

        let mir = MirProgram {
            structs,
            layouts,
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![
                callee_ref,
                callee_val,
                caller_addr_taken,
                caller_self_val,
                caller_non_aliasing,
            ],
        };

        let ir = generate_llvm_ir(&mir);

        // `%_sret` must retain `noalias` on aggregate-returning function definitions.
        assert!(
            ir.contains("define internal void @ichor_fn_rev_ref(ptr noalias noundef nonnull align 8 dereferenceable(16) %_sret"),
            "expected noalias on %_sret in rev_ref definition"
        );

        let fn_body = |name: &str| -> &str {
            let marker = format!("define internal void @ichor_fn_{}(", name);
            let start = ir.find(&marker).expect("function definition present");
            let rest = &ir[start..];
            let end = rest.find("\n}\n").expect("function end present");
            &rest[..end]
        };

        // Address-taken direct call must NOT pass %_l0 directly as sret and must memcpy from staging alloca.
        let body_addr = fn_body("caller_addr_taken");
        assert!(
            !body_addr.contains("call void @ichor_fn_rev_ref(ptr noundef nonnull align 8 %_l0"),
            "aliased addr-taken call must stage sret:\n{}",
            body_addr
        );
        assert!(
            body_addr.contains("call void @llvm.memcpy.p0.p0.i64(ptr align 8 %_l0, ptr align 8 %r"),
            "aliased addr-taken call must memcpy staged sret into %_l0:\n{}",
            body_addr
        );

        // By-value direct and indirect calls must both stage sret and memcpy into %_l0.
        let body_val = fn_body("caller_self_val");
        assert!(
            !body_val.contains("call void @ichor_fn_rev_val(ptr noundef nonnull align 8 %_l0"),
            "aliased by-value direct call must stage sret:\n{}",
            body_val
        );
        assert!(
            !body_val.contains("call void %r")
                || !body_val.contains("(ptr noundef nonnull align 8 %_l0, ptr noundef nonnull align 8 %_l0)"),
            "aliased by-value indirect call must stage sret:\n{}",
            body_val
        );
        assert_eq!(
            body_val
                .matches("call void @llvm.memcpy.p0.p0.i64(ptr align 8 %_l0, ptr align 8 %r")
                .count(),
            2,
            "expected two staged sret memcpys (direct + indirect) in caller_self_val:\n{}",
            body_val
        );

        // Non-aliasing direct call must keep zero-copy %_l1 sret without extra memcpy.
        let body_ok = fn_body("caller_non_aliasing");
        assert!(
            body_ok.contains(
                "call void @ichor_fn_rev_val(ptr noundef nonnull align 8 %_l1, ptr noundef nonnull align 8 %_l0)"
            ),
            "non-aliasing call should pass %_l1 directly as sret:\n{}",
            body_ok
        );
    }

    #[test]
    fn llvm_ir_emits_ssa_for_scalars_and_prunes_unused_helpers_and_allocas() {
        let func = MirFunction {
            name: "compute".to_string(),
            params: vec![0],
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![
                LocalDecl {
                    id: 0,
                    name: "x".to_string(),
                    ty: Type::I64,
                    alias: Default::default(),
                },
                LocalDecl {
                    id: 1,
                    name: "dead_local".to_string(),
                    ty: Type::I64,
                    alias: Default::default(),
                },
                LocalDecl {
                    id: 2,
                    name: "y".to_string(),
                    ty: Type::I64,
                    alias: Default::default(),
                },
                LocalDecl {
                    id: 3,
                    name: "acc".to_string(),
                    ty: Type::I64,
                    alias: Default::default(),
                },
                LocalDecl {
                    id: 4,
                    name: "cond".to_string(),
                    ty: Type::Bool,
                    alias: Default::default(),
                },
                LocalDecl {
                    id: 5,
                    name: "z".to_string(),
                    ty: Type::I64,
                    alias: Default::default(),
                },
            ],
            blocks: vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(0)),
                                Operand::ConstInt(10, Type::I64),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Binary(
                                BinaryOp::Gt,
                                Operand::Copy(Place::Local(2)),
                                Operand::ConstInt(50, Type::I64),
                            ),
                        ),
                    ],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(4)),
                        then_bb: 1,
                        else_bb: 2,
                    },
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(3),
                        Rvalue::Binary(
                            BinaryOp::Sub,
                            Operand::Copy(Place::Local(2)),
                            Operand::ConstInt(1, Type::I64),
                        ),
                    )],
                    terminator: Terminator::Goto(3),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(3),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::Copy(Place::Local(2)),
                            Operand::ConstInt(1, Type::I64),
                        ),
                    )],
                    terminator: Terminator::Goto(3),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 3,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(3)),
                                Operand::ConstInt(2, Type::I64),
                            ),
                        ),
                        MirStmt::Call {
                            dest: None,
                            callee: "println_i64".to_string(),
                            args: vec![Operand::Copy(Place::Local(5))],
                        },
                    ],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(5)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        };

        let mir = MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![func],
        };

        let ir = generate_llvm_ir(&mir);

        // Only multi-block mutable `acc` (%_l3) should have an alloca; x (param), dead_local,
        // y (single-def dominating), cond (single-block), and z (single-block) must NOT alloca.
        assert!(ir.contains("%_l3 = alloca i64"), "multi-block acc must alloca:\n{}", ir);
        assert!(!ir.contains("%_l0 = alloca"), "read-only param x must use SSA %_p0:\n{}", ir);
        assert!(!ir.contains("%_l1 = alloca"), "dead_local must not alloca:\n{}", ir);
        assert!(!ir.contains("%_l2 = alloca"), "single-def y must use SSA:\n{}", ir);
        assert!(!ir.contains("%_l4 = alloca"), "single-block cond must use SSA:\n{}", ir);
        assert!(!ir.contains("%_l5 = alloca"), "single-block z must use SSA:\n{}", ir);
        assert!(ir.contains("add i64 %_p0, 10"), "x must be used directly as %_p0:\n{}", ir);

        // Only @ichor_println_i64 and its format global @.fmt_i64_ln should be emitted.
        assert!(ir.contains("define internal void @ichor_println_i64("), "used helper missing:\n{}", ir);
        assert!(ir.contains("@.fmt_i64_ln ="), "used format global missing:\n{}", ir);
        assert!(!ir.contains("define internal void @ichor_print_i64("), "unused helper emitted:\n{}", ir);
        assert!(!ir.contains("define internal void @ichor_assert("), "unused helper emitted:\n{}", ir);
        assert!(!ir.contains("@.fmt_f64 ="), "unused format global emitted:\n{}", ir);
    }

    #[test]
    fn internal_linkage_for_private_functions_when_main_present() {
        let helper = MirFunction {
            name: "helper".to_string(),
            params: vec![0],
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![LocalDecl {
                id: 0,
                name: "x".to_string(),
                ty: Type::I64,
                alias: ichor_mir::AliasMeta::default(),
            }],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };
        let main_fn = MirFunction {
            name: "main".to_string(),
            params: vec![],
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![LocalDecl {
                id: 0,
                name: "r".to_string(),
                ty: Type::I64,
                alias: ichor_mir::AliasMeta::default(),
            }],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(0),
                    callee: "helper".to_string(),
                    args: vec![Operand::ConstInt(42, Type::I64)],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };
        let mir = MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![helper.clone(), main_fn.clone()],
        };

        let mut many_fns = vec![helper, main_fn];
        for i in 0..14 {
            many_fns.push(MirFunction {
                name: format!("pad_{}", i),
                params: vec![],
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::ConstInt(i as i64, Type::I64))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            });
        }
        let large_mir = MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: many_fns,
        };
        let single_cgus = generate_llvm_ir_cgus(&large_mir, &TargetConfig::default(), false, Some(1));
        assert_eq!(single_cgus.len(), 1);
        assert!(
            single_cgus[0].contains("define internal noundef i64 @ichor_fn_helper("),
            "single-CGU executable with >=16 fns should mark helper internal:\n{}",
            single_cgus[0]
        );

        let multi_cgus = generate_llvm_ir_cgus(&mir, &TargetConfig::default(), false, Some(2));
        assert_eq!(multi_cgus.len(), 2);
        // helper is in CGU 0 and called by main in CGU 1 -> must remain externally visible
        assert!(
            multi_cgus[0].contains("define noundef i64 @ichor_fn_helper("),
            "cross-CGU callee must remain external:\n{}",
            multi_cgus[0]
        );
    }

    #[test]
    fn single_cgu_emits_internal_linkage_for_regular_and_multiversion_fns_and_keeps_main_and_externs_external() {
        let mut mir = make_mir_with_calls_and_mv();
        mir.extern_fns.push(MirExternFn {
            abi: "C".to_string(),
            name: "custom_c_hook".to_string(),
            params: vec![Type::I64],
            return_type: Type::I64,
        });
        let target = TargetConfig::default();
        let all_indices: Vec<usize> = (0..mir.functions.len()).collect();

        // Single-CGU mode (`total_cgus == 1`): regular functions and multiversion dispatchers
        // must be `internal`, while C `@main` and `extern "C"` declarations stay external.
        let single_ir = generate_llvm_ir_for_cgu_target(
            &mir,
            &target,
            false,
            0,
            1,
            &all_indices,
            "x86_64",
            "linux",
        );
        assert!(
            single_ir.contains("define internal noundef i64 @ichor_fn_mv_kernel("),
            "single-CGU multiversion dispatcher must be internal:\n{}",
            single_ir
        );
        assert!(
            single_ir.contains("define internal noundef i64 @ichor_fn_helper_0("),
            "single-CGU regular user function must be internal:\n{}",
            single_ir
        );
        assert!(
            single_ir.contains("define internal noundef i64 @ichor_fn_main("),
            "single-CGU @ichor_fn_main must be internal:\n{}",
            single_ir
        );
        assert!(
            single_ir.contains("define i32 @main("),
            "C @main entry point must remain external:\n{}",
            single_ir
        );
        assert!(
            single_ir.contains("declare i64 @custom_c_hook(i64)"),
            "extern \"C\" declaration must remain external:\n{}",
            single_ir
        );

        // Multi-CGU mode (`total_cgus > 1`): `generate_llvm_ir_for_cgu_target` retains external
        // linkage on regular user functions and multiversion dispatchers.
        let multi_ir = generate_llvm_ir_for_cgu_target(
            &mir,
            &target,
            false,
            0,
            2,
            &all_indices,
            "x86_64",
            "linux",
        );
        assert!(
            multi_ir.contains("define noundef i64 @ichor_fn_mv_kernel("),
            "multi-CGU multiversion dispatcher must remain external:\n{}",
            multi_ir
        );
        assert!(
            multi_ir.contains("define noundef i64 @ichor_fn_helper_0("),
            "multi-CGU regular user function must remain external:\n{}",
            multi_ir
        );
        assert!(
            !multi_ir.contains("define internal noundef i64 @ichor_fn_helper_0("),
            "multi-CGU generate_llvm_ir_for_cgu_target must not internalize regular functions:\n{}",
            multi_ir
        );
    }

    #[test]
    fn scalar_float_inequality_emits_unordered_fcmp_une() {
        let make_cmp_fn = |name: &str, ty: Type, op: BinaryOp, fast_math: bool| MirFunction {
            name: name.to_string(),
            params: vec![1, 2],
            return_type: Type::Bool,
            multiversion: None,
            fast_math,
            locals: vec![
                LocalDecl {
                    id: 0,
                    name: "_ret".to_string(),
                    ty: Type::Bool,
                    alias: AliasMeta::default(),
                },
                LocalDecl {
                    id: 1,
                    name: "a".to_string(),
                    ty: ty.clone(),
                    alias: AliasMeta::default(),
                },
                LocalDecl {
                    id: 2,
                    name: "b".to_string(),
                    ty,
                    alias: AliasMeta::default(),
                },
            ],
            blocks: vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Assign(
                    Place::Local(0),
                    Rvalue::Binary(
                        op,
                        Operand::Copy(Place::Local(1)),
                        Operand::Copy(Place::Local(2)),
                    ),
                )],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        };

        let mir = MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![
                make_cmp_fn("ne_f32", Type::F32, BinaryOp::Ne, false),
                make_cmp_fn("ne_f64", Type::F64, BinaryOp::Ne, false),
                make_cmp_fn("ne_f64_fast", Type::F64, BinaryOp::Ne, true),
                make_cmp_fn("eq_f64", Type::F64, BinaryOp::Eq, false),
            ],
        };

        let cgus = generate_llvm_ir_cgus(&mir, &TargetConfig::default(), false, Some(1));
        assert_eq!(cgus.len(), 1);
        let ir = &cgus[0];

        assert!(
            ir.contains("fcmp une float"),
            "scalar f32 != must emit unordered fcmp une:\n{}",
            ir
        );
        assert!(
            ir.contains("fcmp une double"),
            "scalar f64 != must emit unordered fcmp une:\n{}",
            ir
        );
        assert!(
            ir.contains("fcmp oeq double"),
            "scalar f64 == must remain ordered fcmp oeq:\n{}",
            ir
        );
        assert!(
            !ir.contains("fcmp one"),
            "scalar float != must never emit ordered fcmp one:\n{}",
            ir
        );
        assert!(
            !ir.contains("fcmp nnan"),
            "fcmp must not attach nnan flags even in fast-math functions:\n{}",
            ir
        );
    }

    #[test]
    fn simd_float_inequality_emits_unordered_fcmp_une() {
        let make_simd_cmp_fn = |name: &str, elem: Type, lanes: usize, op: BinaryOp| {
            let vec_ty = Type::Simd {
                elem: Box::new(elem),
                lanes,
            };
            let mask_ty = Type::Simd {
                elem: Box::new(Type::Bool),
                lanes,
            };
            MirFunction {
                name: name.to_string(),
                params: vec![1, 2],
                return_type: mask_ty.clone(),
                multiversion: None,
                fast_math: false,
                locals: vec![
                    LocalDecl {
                        id: 0,
                        name: "_ret".to_string(),
                        ty: mask_ty,
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 1,
                        name: "a".to_string(),
                        ty: vec_ty.clone(),
                        alias: AliasMeta::default(),
                    },
                    LocalDecl {
                        id: 2,
                        name: "b".to_string(),
                        ty: vec_ty.clone(),
                        alias: AliasMeta::default(),
                    },
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::SimdOp(Box::new(SimdOp::Cmp {
                            op,
                            lhs: Operand::Copy(Place::Local(1)),
                            rhs: Operand::Copy(Place::Local(2)),
                            vec_ty,
                        })),
                    )],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            }
        };

        let mir = MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![
                make_simd_cmp_fn("simd_ne_f32x4", Type::F32, 4, BinaryOp::Ne),
                make_simd_cmp_fn("simd_ne_f64x2", Type::F64, 2, BinaryOp::Ne),
                make_simd_cmp_fn("simd_eq_f32x4", Type::F32, 4, BinaryOp::Eq),
            ],
        };

        let cgus = generate_llvm_ir_cgus(&mir, &TargetConfig::default(), false, Some(1));
        assert_eq!(cgus.len(), 1);
        let ir = &cgus[0];

        assert!(
            ir.contains("fcmp une <4 x float>"),
            "SIMD f32x4 != must emit unordered fcmp une:\n{}",
            ir
        );
        assert!(
            ir.contains("fcmp une <2 x double>"),
            "SIMD f64x2 != must emit unordered fcmp une:\n{}",
            ir
        );
        assert!(
            ir.contains("fcmp oeq <4 x float>"),
            "SIMD f32x4 == must remain ordered fcmp oeq:\n{}",
            ir
        );
        assert!(
            !ir.contains("fcmp one"),
            "SIMD float != must never emit ordered fcmp one:\n{}",
            ir
        );
    }
}
