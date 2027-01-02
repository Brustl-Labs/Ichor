use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, InstBuilder, MemFlags, StackSlot, StackSlotData, StackSlotKind, Value};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_module::{FuncId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

use crate::llvm_backend::is_aggregate;

const RUNTIME_SHIM_C: &str = r#"#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
void ichor_print_i64(int64_t v) { printf("%lld", (long long)v); }
void ichor_println_i64(int64_t v) { printf("%lld\n", (long long)v); }
void ichor_print_f64(double v) { printf("%.6f", v); }
void ichor_println_f64(double v) { printf("%.6f\n", v); }
void ichor_print_f32(float v) { printf("%.6f", (double)v); }
void ichor_println_f32(float v) { printf("%.6f\n", (double)v); }
void ichor_print_bool(uint8_t v) { printf("%s", v ? "true" : "false"); }
void ichor_println_bool(uint8_t v) { printf("%s\n", v ? "true" : "false"); }
void ichor_assert(uint8_t cond) { if (!cond) { fprintf(stderr, "assertion failed\n"); exit(101); } }
void ichor_assert_eq(int64_t a, int64_t b) { if (a != b) { fprintf(stderr, "assertion failed: %lld != %lld\n", (long long)a, (long long)b); exit(101); } }
void ichor_panic(void) { fprintf(stderr, "explicit panic\n"); exit(101); }
"#;

fn align_shift(align: usize) -> u8 {
    align.max(1).trailing_zeros() as u8
}

fn clif_scalar_type(ty: &Type, ptr_ty: types::Type) -> types::Type {
    match ty {
        Type::I64 | Type::U64 => types::I64,
        Type::I32 | Type::U32 | Type::Char => types::I32,
        Type::I16 | Type::U16 => types::I16,
        Type::I8 | Type::U8 => types::I8,
        Type::F32 => types::F32,
        Type::F64 => types::F64,
        Type::Bool | Type::Unit | Type::Never | Type::Error => types::I8,
        Type::Ref { .. }
        | Type::RawPtr { .. }
        | Type::Box(_)
        | Type::Str
        | Type::Enum(_)
        | Type::Generic { .. }
        | Type::Tuple(_)
        | Type::Slice(_)
        | Type::FnPtr { .. }
        | Type::Closure { .. }
        | Type::TypeParam(_) => ptr_ty,
        Type::Struct(_) | Type::Array { .. } | Type::Simd { .. } => ptr_ty,
    }
}

fn build_object_module(opt_level: u8) -> Result<ObjectModule, Diagnostic> {
    let mut flag_builder = settings::builder();
    let clif_opt = match opt_level {
        0 => "none",
        1 => "speed",
        _ => "speed",
    };
    flag_builder
        .set("opt_level", clif_opt)
        .map_err(|e| Diagnostic::error("E0420", format!("cranelift flag error: {}", e), Span::dummy()))?;
    flag_builder
        .set("is_pic", "true")
        .map_err(|e| Diagnostic::error("E0420", format!("cranelift flag error: {}", e), Span::dummy()))?;

    let isa_builder = cranelift_native::builder().map_err(|e| {
        Diagnostic::error(
            "E0421",
            format!("host machine not supported by Cranelift: {}", e),
            Span::dummy(),
        )
    })?;
    let isa = isa_builder
        .finish(settings::Flags::new(flag_builder))
        .map_err(|e| Diagnostic::error("E0422", format!("cranelift ISA error: {}", e), Span::dummy()))?;

    let obj_builder = ObjectBuilder::new(
        isa,
        "ichor_module",
        cranelift_module::default_libcall_names(),
    )
    .map_err(|e| Diagnostic::error("E0423", format!("cranelift object builder error: {}", e), Span::dummy()))?;

    Ok(ObjectModule::new(obj_builder))
}

struct ExternDecls {
    malloc: FuncId,
    free: FuncId,
    print_i64: FuncId,
    println_i64: FuncId,
    print_f64: FuncId,
    println_f64: FuncId,
    print_f32: FuncId,
    println_f32: FuncId,
    print_bool: FuncId,
    println_bool: FuncId,
    assert_fn: FuncId,
    assert_eq_fn: FuncId,
    panic_fn: FuncId,
    fmod: FuncId,
    fmodf: FuncId,
}

fn declare_externs(module: &mut ObjectModule) -> Result<ExternDecls, Diagnostic> {
    let ptr_ty = module.target_config().pointer_type();
    let cc = module.isa().default_call_conv();

    let mut decl = |name: &str, params: &[types::Type], ret: Option<types::Type>| -> Result<FuncId, Diagnostic> {
        let mut sig = module.make_signature();
        sig.call_conv = cc;
        for &p in params {
            sig.params.push(AbiParam::new(p));
        }
        if let Some(r) = ret {
            sig.returns.push(AbiParam::new(r));
        }
        module
            .declare_function(name, Linkage::Import, &sig)
            .map_err(|e| Diagnostic::error("E0424", format!("cranelift declare `{}`: {}", name, e), Span::dummy()))
    };

    Ok(ExternDecls {
        malloc: decl("malloc", &[types::I64], Some(ptr_ty))?,
        free: decl("free", &[ptr_ty], None)?,
        print_i64: decl("ichor_print_i64", &[types::I64], None)?,
        println_i64: decl("ichor_println_i64", &[types::I64], None)?,
        print_f64: decl("ichor_print_f64", &[types::F64], None)?,
        println_f64: decl("ichor_println_f64", &[types::F64], None)?,
        print_f32: decl("ichor_print_f32", &[types::F32], None)?,
        println_f32: decl("ichor_println_f32", &[types::F32], None)?,
        print_bool: decl("ichor_print_bool", &[types::I8], None)?,
        println_bool: decl("ichor_println_bool", &[types::I8], None)?,
        assert_fn: decl("ichor_assert", &[types::I8], None)?,
        assert_eq_fn: decl("ichor_assert_eq", &[types::I64, types::I64], None)?,
        panic_fn: decl("ichor_panic", &[], None)?,
        fmod: decl("fmod", &[types::F64, types::F64], Some(types::F64))?,
        fmodf: decl("fmodf", &[types::F32, types::F32], Some(types::F32))?,
    })
}

fn check_cranelift_supported(mir: &MirProgram) -> Result<(), Diagnostic> {
    for func in &mir.functions {
        if func.multiversion.is_some() {
            return Err(Diagnostic::error(
                "E0429",
                "Cranelift backend does not support `#[multiversion]`; use `--backend=llvm` or `--backend=auto`",
                Span::dummy(),
            ));
        }
        if matches!(func.return_type, Type::Simd { .. })
            || func.locals.iter().any(|l| matches!(l.ty, Type::Simd { .. }))
        {
            return Err(Diagnostic::error(
                "E0429",
                "Cranelift backend does not support portable `Simd<T, N>` vectors; use `--backend=llvm` or `--backend=auto`",
                Span::dummy(),
            ));
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::SimdStore { .. }
                    | MirStmt::Assign(_, Rvalue::SimdOp { .. }) => {
                        return Err(Diagnostic::error(
                            "E0429",
                            "Cranelift backend does not support portable `Simd<T, N>` operations; use `--backend=llvm` or `--backend=auto`",
                            Span::dummy(),
                        ));
                    }
                    MirStmt::Call { callee, .. }
                        if matches!(
                            callee.as_str(),
                            "cpu_has_avx2" | "cpu_has_fma" | "cpu_has_sse4_2"
                        ) =>
                    {
                        return Err(Diagnostic::error(
                            "E0429",
                            "Cranelift backend does not support CPU feature intrinsics; use `--backend=llvm` or `--backend=auto`",
                            Span::dummy(),
                        ));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Signature of a user function defined in another compilation unit (module)
/// that may be called via `Linkage::Import` from the current Cranelift `ObjectModule`.
#[derive(Debug, Clone)]
pub struct ExternalFnSig {
    pub name: String,
    pub params: Vec<Type>,
    pub return_type: Type,
}

/// Returns `true` if `mir` contains only constructs supported by the Cranelift backend.
pub fn cranelift_supports_mir(mir: &MirProgram) -> bool {
    check_cranelift_supported(mir).is_ok()
}

fn compile_mir_into_module(
    mir: &MirProgram,
    module: &mut ObjectModule,
    overflow_checks: bool,
    external_fns: &[ExternalFnSig],
    export_user_fns: bool,
    mut clif_dump: Option<&mut String>,
) -> Result<(), Diagnostic> {
    check_cranelift_supported(mir)?;
    let ptr_ty = module.target_config().pointer_type();
    let cc = module.isa().default_call_conv();
    let externs = declare_externs(module)?;

    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();

    // Forward declare all user functions defined in this module
    let mut user_funcs: HashMap<String, (FuncId, Type, Vec<Type>)> = HashMap::new();
    let mut defined_names: HashSet<&str> = HashSet::with_capacity(mir.functions.len());
    let local_fn_linkage = if export_user_fns {
        Linkage::Export
    } else {
        Linkage::Local
    };
    for func in &mir.functions {
        let mut sig = module.make_signature();
        sig.call_conv = cc;
        if is_aggregate(&func.return_type) {
            sig.params.push(AbiParam::new(ptr_ty));
        }
        let mut ptypes = Vec::with_capacity(func.params.len());
        for &pid in &func.params {
            let pty = func.locals[pid].ty.clone();
            sig.params.push(AbiParam::new(clif_scalar_type(&pty, ptr_ty)));
            ptypes.push(pty);
        }
        if func.return_type != Type::Unit && !is_aggregate(&func.return_type) {
            sig.returns
                .push(AbiParam::new(clif_scalar_type(&func.return_type, ptr_ty)));
        }
        let sym = format!("ichor_fn_{}", func.name);
        let fid = module
            .declare_function(&sym, local_fn_linkage, &sig)
            .map_err(|e| Diagnostic::error("E0425", format!("cranelift declare `{}`: {}", sym, e), Span::dummy()))?;
        defined_names.insert(func.name.as_str());
        user_funcs.insert(func.name.clone(), (fid, func.return_type.clone(), ptypes));
    }

    // Declare cross-module user functions actually referenced by calls in this module as Imports
    let mut called_names: HashSet<&str> = HashSet::new();
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    called_names.insert(callee.as_str());
                }
            }
        }
    }

    if !external_fns.is_empty() {
        for ext in external_fns {
            if defined_names.contains(ext.name.as_str()) || !called_names.contains(ext.name.as_str())
            {
                continue;
            }
            let mut sig = module.make_signature();
            sig.call_conv = cc;
            if is_aggregate(&ext.return_type) {
                sig.params.push(AbiParam::new(ptr_ty));
            }
            for pty in &ext.params {
                sig.params.push(AbiParam::new(clif_scalar_type(pty, ptr_ty)));
            }
            if ext.return_type != Type::Unit && !is_aggregate(&ext.return_type) {
                sig.returns
                    .push(AbiParam::new(clif_scalar_type(&ext.return_type, ptr_ty)));
            }
            let sym = format!("ichor_fn_{}", ext.name);
            let fid = module
                .declare_function(&sym, Linkage::Import, &sig)
                .map_err(|e| {
                    Diagnostic::error("E0425", format!("cranelift declare `{}`: {}", sym, e), Span::dummy())
                })?;
            user_funcs.insert(
                ext.name.clone(),
                (fid, ext.return_type.clone(), ext.params.clone()),
            );
        }
    }

    // Declare any called `eco_*` runtime intrinsics as external C ABI imports (`ichor_eco_*`)
    let mut eco_callees: Vec<&str> = called_names
        .iter()
        .copied()
        .filter(|name| name.starts_with("eco_"))
        .collect();
    eco_callees.sort_unstable();
    for callee in eco_callees {
        if let Some((param_tys, ret_ty)) =
            crate::ecosystem_runtime_c::eco_intrinsic_signature(callee)
        {
            let mut sig = module.make_signature();
            sig.call_conv = cc;
            for pty in param_tys {
                sig.params.push(AbiParam::new(clif_scalar_type(pty, ptr_ty)));
            }
            if ret_ty != Type::Unit {
                sig.returns
                    .push(AbiParam::new(clif_scalar_type(&ret_ty, ptr_ty)));
            }
            let sym = format!("ichor_{}", callee);
            let fid = module
                .declare_function(&sym, Linkage::Import, &sig)
                .map_err(|e| {
                    Diagnostic::error(
                        "E0425",
                        format!("cranelift declare `{}`: {}", sym, e),
                        Span::dummy(),
                    )
                })?;
            user_funcs.insert(callee.to_string(), (fid, ret_ty, param_tys.to_vec()));
        }
    }

    let mut ctx = module.make_context();
    let mut fb_ctx = FunctionBuilderContext::new();

    for func in &mir.functions {
        let (fid, _, _) = &user_funcs[&func.name];
        ctx.func.signature = module
            .declarations()
            .get_function_decl(*fid)
            .signature
            .clone();

        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let mut lowerer = ClifFnLowerer {
                builder: &mut builder,
                module,
                mir,
                func,
                structs: &struct_map,
                user_funcs: &user_funcs,
                externs: &externs,
                ptr_ty,
                overflow_checks,
                local_slots: Vec::new(),
                sret_param: None,
                clif_blocks: Vec::new(),
            };
            lowerer.lower();
            builder.seal_all_blocks();
            builder.finalize();
        }

        if let Some(dump) = clif_dump.as_deref_mut() {
            dump.push_str(&format!("; fn {}\n{}\n", func.name, ctx.func.display()));
        }

        module
            .define_function(*fid, &mut ctx)
            .map_err(|e| Diagnostic::error("E0426", format!("cranelift define `{}`: {}", func.name, e), Span::dummy()))?;
        module.clear_context(&mut ctx);
    }

    // Emit C `main` entry point calling `ichor_fn_main` only in the module that defines `main`
    if defined_names.contains("main") {
        if let Some((main_fid, main_ret_ty, _)) = user_funcs.get("main").cloned() {
            let mut main_sig = module.make_signature();
            main_sig.call_conv = cc;
            main_sig.returns.push(AbiParam::new(types::I32));
            let entry_fid = module
                .declare_function("main", Linkage::Export, &main_sig)
                .map_err(|e| Diagnostic::error("E0427", format!("cranelift declare `main`: {}", e), Span::dummy()))?;

            ctx.func.signature = main_sig;
            {
                let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
                let bb = builder.create_block();
                builder.switch_to_block(bb);
                let callee = module.declare_func_in_func(main_fid, builder.func);
                let call = builder.ins().call(callee, &[]);
                let ret_i32 = match main_ret_ty {
                    Type::Unit => builder.ins().iconst(types::I32, 0),
                    Type::I32 => builder.inst_results(call)[0],
                    Type::I64 | Type::U64 => {
                        let v = builder.inst_results(call)[0];
                        builder.ins().ireduce(types::I32, v)
                    }
                    Type::Bool => {
                        let v = builder.inst_results(call)[0];
                        builder.ins().uextend(types::I32, v)
                    }
                    _ => builder.ins().iconst(types::I32, 0),
                };
                builder.ins().return_(&[ret_i32]);
                builder.seal_all_blocks();
                builder.finalize();
            }

            if let Some(dump) = clif_dump {
                dump.push_str(&format!("; main wrapper\n{}\n", ctx.func.display()));
            }

            module
                .define_function(entry_fid, &mut ctx)
                .map_err(|e| Diagnostic::error("E0428", format!("cranelift define `main`: {}", e), Span::dummy()))?;
            module.clear_context(&mut ctx);
        }
    }

    Ok(())
}

struct ClifFnLowerer<'a, 'b> {
    builder: &'a mut FunctionBuilder<'b>,
    module: &'a mut ObjectModule,
    mir: &'a MirProgram,
    func: &'a MirFunction,
    structs: &'a HashMap<String, StructInfo>,
    user_funcs: &'a HashMap<String, (FuncId, Type, Vec<Type>)>,
    externs: &'a ExternDecls,
    ptr_ty: types::Type,
    overflow_checks: bool,
    local_slots: Vec<StackSlot>,
    sret_param: Option<Value>,
    clif_blocks: Vec<cranelift_codegen::ir::Block>,
}

impl<'a, 'b> ClifFnLowerer<'a, 'b> {
    fn layout(&self, ty: &Type) -> TypeLayout {
        layout_of(ty, &self.mir.layouts)
    }

    fn lower(&mut self) {
        let entry_bb = self.builder.create_block();
        self.builder.append_block_params_for_function_params(entry_bb);
        self.builder.switch_to_block(entry_bb);

        // Allocate stack slots for all locals with identical alignment & size to LLVM
        for decl in &self.func.locals {
            let l = self.layout(&decl.ty);
            let slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                l.size.max(1) as u32,
                align_shift(l.align),
            ));
            self.local_slots.push(slot);
        }

        let incoming_params: Vec<Value> = self.builder.block_params(entry_bb).to_vec();
        let mut p_idx = 0usize;
        if is_aggregate(&self.func.return_type) {
            self.sret_param = Some(incoming_params[0]);
            p_idx = 1;
        }

        for &pid in &self.func.params {
            let pval = incoming_params[p_idx];
            p_idx += 1;
            let ty = self.func.locals[pid].ty.clone();
            let dst_addr = self.builder.ins().stack_addr(self.ptr_ty, self.local_slots[pid], 0);
            if is_aggregate(&ty) {
                let l = self.layout(&ty);
                let sz = self.builder.ins().iconst(self.ptr_ty, l.size as i64);
                self.builder
                    .call_memcpy(self.module.target_config(), dst_addr, pval, sz);
            } else {
                self.builder.ins().store(MemFlags::trusted(), pval, dst_addr, 0);
            }
        }

        // Pre-create Cranelift blocks for each MIR basic block
        for _ in &self.func.blocks {
            self.clif_blocks.push(self.builder.create_block());
        }

        if !self.clif_blocks.is_empty() {
            self.builder.ins().jump(self.clif_blocks[0], &[]);
        } else {
            self.builder.ins().return_(&[]);
            return;
        }

        for (bi, bb) in self.func.blocks.iter().enumerate() {
            self.builder.switch_to_block(self.clif_blocks[bi]);
            for stmt in &bb.stmts {
                self.lower_stmt(stmt);
            }
            self.lower_terminator(&bb.terminator);
        }
    }

    fn lower_terminator(&mut self, term: &Terminator) {
        match term {
            Terminator::Goto(target) => {
                self.builder.ins().jump(self.clif_blocks[*target], &[]);
            }
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let (cval, _) = self.lower_scalar_operand(cond);
                self.builder.ins().brif(
                    cval,
                    self.clif_blocks[*then_bb],
                    &[],
                    self.clif_blocks[*else_bb],
                    &[],
                );
            }
            Terminator::Return(opt) => {
                if self.func.return_type == Type::Unit {
                    self.builder.ins().return_(&[]);
                } else if is_aggregate(&self.func.return_type) {
                    if let (Some(sret), Some(op)) = (self.sret_param, opt) {
                        let (src_addr, ty) = self.lower_aggregate_addr(op);
                        let l = self.layout(&ty);
                        let sz = self.builder.ins().iconst(self.ptr_ty, l.size as i64);
                        self.builder
                            .call_memcpy(self.module.target_config(), sret, src_addr, sz);
                    }
                    self.builder.ins().return_(&[]);
                } else if let Some(op) = opt {
                    let (v, _) = self.lower_scalar_operand(op);
                    self.builder.ins().return_(&[v]);
                } else {
                    let cty = clif_scalar_type(&self.func.return_type, self.ptr_ty);
                    let z = if cty == types::F64 {
                        self.builder.ins().f64const(0.0)
                    } else {
                        self.builder.ins().iconst(cty, 0)
                    };
                    self.builder.ins().return_(&[z]);
                }
            }
            Terminator::Unreachable => {
                if self.func.return_type == Type::Unit {
                    self.builder.ins().return_(&[]);
                } else {
                    self.builder
                        .ins()
                        .trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));
                }
            }
            Terminator::Trap => {
                self.builder
                    .ins()
                    .trap(cranelift_codegen::ir::TrapCode::unwrap_user(1));
            }
        }
    }

    fn lower_stmt(&mut self, stmt: &MirStmt) {
        match stmt {
            MirStmt::Drop { place, ty, shallow } => {
                let (addr, _) = self.lower_place_addr(place);
                if *shallow {
                    self.lower_shallow_box_drop_addr(addr);
                } else {
                    self.lower_drop_addr(addr, ty);
                }
            }
            MirStmt::Call { dest, callee, args } => {
                self.lower_call(*dest, callee, args);
            }
            MirStmt::Assign(place, rval) => {
                let (dst_addr, dst_ty) = self.lower_place_addr(place);
                self.lower_rvalue_into(dst_addr, &dst_ty, rval);
            }
            MirStmt::BoundsCheck { index, len } => {
                let (mut idx_val, idx_ty) = self.lower_scalar_operand(index);
                if !matches!(idx_ty, Type::I64 | Type::U64) {
                    if idx_ty.is_unsigned() {
                        idx_val = self.builder.ins().uextend(types::I64, idx_val);
                    } else {
                        idx_val = self.builder.ins().sextend(types::I64, idx_val);
                    }
                }
                let limit = self.builder.ins().iconst(types::I64, *len as i64);
                let oob = self
                    .builder
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThanOrEqual, idx_val, limit);
                self.builder
                    .ins()
                    .trapnz(oob, cranelift_codegen::ir::TrapCode::unwrap_user(1));
            }
            MirStmt::CallIndirect { .. } | MirStmt::SimdStore { .. } => {
                unreachable!("CallIndirect/SIMD routed to C/LLVM backend");
            }
        }
    }

    fn lower_shallow_box_drop_addr(&mut self, slot_addr: Value) {
        let heap_ptr = self
            .builder
            .ins()
            .load(self.ptr_ty, MemFlags::trusted(), slot_addr, 0);
        let free_ref = self
            .module
            .declare_func_in_func(self.externs.free, self.builder.func);
        self.builder.ins().call(free_ref, &[heap_ptr]);
    }

    fn lower_drop_addr(&mut self, slot_addr: Value, ty: &Type) {
        match ty {
            Type::Box(inner) => {
                let heap_ptr = self
                    .builder
                    .ins()
                    .load(self.ptr_ty, MemFlags::trusted(), slot_addr, 0);
                if inner.needs_drop(self.structs) {
                    self.lower_drop_addr(heap_ptr, inner);
                }
                let free_ref = self
                    .module
                    .declare_func_in_func(self.externs.free, self.builder.func);
                self.builder.ins().call(free_ref, &[heap_ptr]);
            }
            Type::Struct(name) => {
                if let Some(sl) = self.mir.layouts.get(name).cloned() {
                    for field in &sl.fields {
                        if field.ty.needs_drop(self.structs) {
                            let faddr = if field.offset == 0 {
                                slot_addr
                            } else {
                                self.builder.ins().iadd_imm(slot_addr, field.offset as i64)
                            };
                            self.lower_drop_addr(faddr, &field.ty);
                        }
                    }
                }
            }
            Type::Array { elem, len }
                if elem.needs_drop(self.structs) => {
                    let elem_sz = layout_of(elem, &self.mir.layouts).size;
                    for i in 0..*len {
                        let off = (i * elem_sz) as i64;
                        let eaddr = if off == 0 {
                            slot_addr
                        } else {
                            self.builder.ins().iadd_imm(slot_addr, off)
                        };
                        self.lower_drop_addr(eaddr, elem);
                    }
                }
            _ => {}
        }
    }

    fn lower_call(&mut self, dest: Option<LocalId>, callee: &str, args: &[Operand]) {
        if callee == "assert" {
            let (v, _) = self.lower_scalar_operand(&args[0]);
            let fref = self
                .module
                .declare_func_in_func(self.externs.assert_fn, self.builder.func);
            self.builder.ins().call(fref, &[v]);
            return;
        }
        if callee == "assert_eq" {
            let (a, _) = self.lower_scalar_operand(&args[0]);
            let (b, _) = self.lower_scalar_operand(&args[1]);
            let fref = self
                .module
                .declare_func_in_func(self.externs.assert_eq_fn, self.builder.func);
            self.builder.ins().call(fref, &[a, b]);
            return;
        }
        if callee == "panic" {
            let fref = self
                .module
                .declare_func_in_func(self.externs.panic_fn, self.builder.func);
            self.builder.ins().call(fref, &[]);
            return;
        }

        let builtin_fid = match callee {
            "print_i64" => Some(self.externs.print_i64),
            "println_i64" => Some(self.externs.println_i64),
            "print_f64" => Some(self.externs.print_f64),
            "println_f64" => Some(self.externs.println_f64),
            "print_f32" => Some(self.externs.print_f32),
            "println_f32" => Some(self.externs.println_f32),
            "print_bool" => Some(self.externs.print_bool),
            "println_bool" => Some(self.externs.println_bool),
            _ => None,
        };
        if let Some(fid) = builtin_fid {
            let (v, _) = self.lower_scalar_operand(&args[0]);
            let fref = self.module.declare_func_in_func(fid, self.builder.func);
            self.builder.ins().call(fref, &[v]);
            return;
        }

        let (fid, ret_ty, param_tys) = self.user_funcs[callee].clone();
        let ret_is_agg = is_aggregate(&ret_ty);

        let mut call_args = Vec::new();
        if ret_is_agg {
            let sret_addr = if let Some(d) = dest {
                self.builder
                    .ins()
                    .stack_addr(self.ptr_ty, self.local_slots[d], 0)
            } else {
                let l = self.layout(&ret_ty);
                let tmp_slot = self.builder.create_sized_stack_slot(StackSlotData::new(
                    StackSlotKind::ExplicitSlot,
                    l.size.max(1) as u32,
                    align_shift(l.align),
                ));
                self.builder.ins().stack_addr(self.ptr_ty, tmp_slot, 0)
            };
            call_args.push(sret_addr);
        }

        for (arg, pty) in args.iter().zip(param_tys.iter()) {
            if is_aggregate(pty) {
                let (addr, _) = self.lower_aggregate_addr(arg);
                call_args.push(addr);
            } else {
                let (val, _) = self.lower_scalar_operand(arg);
                call_args.push(val);
            }
        }

        let fref = self.module.declare_func_in_func(fid, self.builder.func);
        let inst = self.builder.ins().call(fref, &call_args);

        if !ret_is_agg && ret_ty != Type::Unit {
            if let Some(d) = dest {
                let res = self.builder.inst_results(inst)[0];
                let dst_addr = self
                    .builder
                    .ins()
                    .stack_addr(self.ptr_ty, self.local_slots[d], 0);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), res, dst_addr, 0);
            }
        }
    }

    fn lower_rvalue_into(&mut self, dst_addr: Value, dst_ty: &Type, rval: &Rvalue) {
        match rval {
            Rvalue::Use(op) => {
                if is_aggregate(dst_ty) {
                    let (src_addr, _) = self.lower_aggregate_addr(op);
                    let l = self.layout(dst_ty);
                    let sz = self.builder.ins().iconst(self.ptr_ty, l.size as i64);
                    self.builder
                        .call_memcpy(self.module.target_config(), dst_addr, src_addr, sz);
                } else if *dst_ty != Type::Unit {
                    let (val, _) = self.lower_scalar_operand(op);
                    self.builder
                        .ins()
                        .store(MemFlags::trusted(), val, dst_addr, 0);
                }
            }
            Rvalue::Unary(op, inner) => {
                let (v, ty) = self.lower_scalar_operand(inner);
                let res = match op {
                    UnaryOp::Neg => {
                        if matches!(ty, Type::F32 | Type::F64) {
                            self.builder.ins().fneg(v)
                        } else if self.overflow_checks && ty.is_integer() {
                            let cty = clif_scalar_type(&ty, self.ptr_ty);
                            let zero = self.builder.ins().iconst(cty, 0);
                            self.lower_checked_int_op(BinaryOp::Sub, &ty, zero, v)
                        } else {
                            self.builder.ins().ineg(v)
                        }
                    }
                    UnaryOp::Not => {
                        if ty == Type::Bool {
                            self.builder.ins().bxor_imm(v, 1)
                        } else {
                            self.builder.ins().bnot(v)
                        }
                    }
                    UnaryOp::BitNot => self.builder.ins().bnot(v),
                };
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), res, dst_addr, 0);
            }
            Rvalue::Binary(op, lhs, rhs) => {
                let (lv, lty) = self.lower_scalar_operand(lhs);
                let (rv, _) = self.lower_scalar_operand(rhs);
                let res = self.lower_binary_op(*op, &lty, lv, rv);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), res, dst_addr, 0);
            }
            Rvalue::Ref { place, .. } => {
                let (p, _) = self.lower_place_addr(place);
                self.builder.ins().store(MemFlags::trusted(), p, dst_addr, 0);
            }
            Rvalue::Cast(op, target_ty) => {
                let (v, src_ty) = self.lower_scalar_operand(op);
                let cast_v = self.lower_cast(v, &src_ty, target_ty);
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), cast_v, dst_addr, 0);
            }
            Rvalue::BoxNew { value, inner_ty } => {
                let l = self.layout(inner_ty);
                let sz = self.builder.ins().iconst(types::I64, l.size.max(1) as i64);
                let malloc_ref = self
                    .module
                    .declare_func_in_func(self.externs.malloc, self.builder.func);
                let call = self.builder.ins().call(malloc_ref, &[sz]);
                let heap_ptr = self.builder.inst_results(call)[0];
                if is_aggregate(inner_ty) {
                    let (src_addr, _) = self.lower_aggregate_addr(value);
                    let csz = self.builder.ins().iconst(self.ptr_ty, l.size as i64);
                    self.builder
                        .call_memcpy(self.module.target_config(), heap_ptr, src_addr, csz);
                } else {
                    let (v, _) = self.lower_scalar_operand(value);
                    self.builder
                        .ins()
                        .store(MemFlags::trusted(), v, heap_ptr, 0);
                }
                self.builder
                    .ins()
                    .store(MemFlags::trusted(), heap_ptr, dst_addr, 0);
            }
            Rvalue::StructInit { name, fields } => {
                if let Some(sl) = self.mir.layouts.get(name).cloned() {
                    for (fname, fop) in fields {
                        if let Some(fl) = sl.fields.iter().find(|f| f.name == *fname) {
                            let faddr = if fl.offset == 0 {
                                dst_addr
                            } else {
                                self.builder.ins().iadd_imm(dst_addr, fl.offset as i64)
                            };
                            self.lower_rvalue_into(faddr, &fl.ty, &Rvalue::Use(fop.clone()));
                        }
                    }
                }
            }
            Rvalue::ArrayInit { elems, elem_ty } => {
                let elem_l = self.layout(elem_ty);
                let stride = (elem_l.size + elem_l.align - 1) & !(elem_l.align - 1);
                for (i, e) in elems.iter().enumerate() {
                    let off = (i * stride) as i64;
                    let eaddr = if off == 0 {
                        dst_addr
                    } else {
                        self.builder.ins().iadd_imm(dst_addr, off)
                    };
                    self.lower_rvalue_into(eaddr, elem_ty, &Rvalue::Use(e.clone()));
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
                let stride = ((elem_l.size + elem_l.align - 1) & !(elem_l.align - 1)) as i64;
                let agg = is_aggregate(elem_ty);
                let val_v = if agg {
                    self.lower_aggregate_addr(value).0
                } else {
                    self.lower_scalar_operand(value).0
                };

                let loop_hdr = self.builder.create_block();
                let loop_exit = self.builder.create_block();
                self.builder.append_block_param(loop_hdr, types::I64);
                let zero = self.builder.ins().iconst(types::I64, 0);
                self.builder.ins().jump(loop_hdr, &[zero]);

                self.builder.switch_to_block(loop_hdr);
                let idx = self.builder.block_params(loop_hdr)[0];
                let off = self.builder.ins().imul_imm(idx, stride);
                let eaddr = self.builder.ins().iadd(dst_addr, off);
                if agg {
                    let sz = self.builder.ins().iconst(self.ptr_ty, elem_l.size as i64);
                    self.builder
                        .call_memcpy(self.module.target_config(), eaddr, val_v, sz);
                } else {
                    self.builder
                        .ins()
                        .store(MemFlags::trusted(), val_v, eaddr, 0);
                }
                let next = self.builder.ins().iadd_imm(idx, 1);
                let limit = self.builder.ins().iconst(types::I64, *len as i64);
                let cond = self.builder.ins().icmp(IntCC::UnsignedLessThan, next, limit);
                self.builder
                    .ins()
                    .brif(cond, loop_hdr, &[next], loop_exit, &[]);

                self.builder.switch_to_block(loop_exit);
            }
            Rvalue::SimdOp { .. } => {
                unreachable!("SIMD rejected by check_cranelift_supported");
            }
        }
    }

    fn lower_checked_int_op(&mut self, op: BinaryOp, ty: &Type, lv: Value, rv: Value) -> Value {
        let is_unsigned = ty.is_unsigned();
        let trap = cranelift_codegen::ir::TrapCode::unwrap_user(2);
        let cty = clif_scalar_type(ty, self.ptr_ty);
        match op {
            BinaryOp::Add => {
                let res = self.builder.ins().iadd(lv, rv);
                let ovf = if is_unsigned {
                    self.builder.ins().icmp(IntCC::UnsignedLessThan, res, lv)
                } else {
                    let xa = self.builder.ins().bxor(lv, res);
                    let xb = self.builder.ins().bxor(rv, res);
                    let both = self.builder.ins().band(xa, xb);
                    let zero = self.builder.ins().iconst(cty, 0);
                    self.builder.ins().icmp(IntCC::SignedLessThan, both, zero)
                };
                self.builder.ins().trapnz(ovf, trap);
                res
            }
            BinaryOp::Sub => {
                let res = self.builder.ins().isub(lv, rv);
                let ovf = if is_unsigned {
                    self.builder.ins().icmp(IntCC::UnsignedLessThan, lv, rv)
                } else {
                    let x1 = self.builder.ins().bxor(lv, rv);
                    let x2 = self.builder.ins().bxor(lv, res);
                    let both = self.builder.ins().band(x1, x2);
                    let zero = self.builder.ins().iconst(cty, 0);
                    self.builder.ins().icmp(IntCC::SignedLessThan, both, zero)
                };
                self.builder.ins().trapnz(ovf, trap);
                res
            }
            BinaryOp::Mul => {
                let bits = match ty {
                    Type::I8 | Type::U8 => 8,
                    Type::I16 | Type::U16 => 16,
                    Type::I32 | Type::U32 => 32,
                    _ => 64,
                };
                if bits < 64 {
                    if is_unsigned {
                        let a = self.builder.ins().uextend(types::I64, lv);
                        let b = self.builder.ins().uextend(types::I64, rv);
                        let prod = self.builder.ins().imul(a, b);
                        let hi = self.builder.ins().ushr_imm(prod, bits as i64);
                        let ovf = self.builder.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                        self.builder.ins().trapnz(ovf, trap);
                        self.builder.ins().ireduce(cty, prod)
                    } else {
                        let a = self.builder.ins().sextend(types::I64, lv);
                        let b = self.builder.ins().sextend(types::I64, rv);
                        let prod = self.builder.ins().imul(a, b);
                        let lo = self.builder.ins().ireduce(cty, prod);
                        let check = self.builder.ins().sextend(types::I64, lo);
                        let ovf = self.builder.ins().icmp(IntCC::NotEqual, prod, check);
                        self.builder.ins().trapnz(ovf, trap);
                        lo
                    }
                } else {
                    let lo = self.builder.ins().imul(lv, rv);
                    if is_unsigned {
                        let hi = self.builder.ins().umulhi(lv, rv);
                        let ovf = self.builder.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                        self.builder.ins().trapnz(ovf, trap);
                    } else {
                        let hi = self.builder.ins().smulhi(lv, rv);
                        let sign = self.builder.ins().sshr_imm(lo, 63);
                        let ovf = self.builder.ins().icmp(IntCC::NotEqual, hi, sign);
                        self.builder.ins().trapnz(ovf, trap);
                    }
                    lo
                }
            }
            _ => unreachable!(),
        }
    }

    fn lower_binary_op(&mut self, op: BinaryOp, ty: &Type, lv: Value, rv: Value) -> Value {
        if matches!(ty, Type::F32 | Type::F64) {
            return match op {
                BinaryOp::Add => self.builder.ins().fadd(lv, rv),
                BinaryOp::Sub => self.builder.ins().fsub(lv, rv),
                BinaryOp::Mul => self.builder.ins().fmul(lv, rv),
                BinaryOp::Div => self.builder.ins().fdiv(lv, rv),
                BinaryOp::Rem => {
                    let fid = match ty {
                        Type::F32 => self.externs.fmodf,
                        Type::F64 => self.externs.fmod,
                        _ => unreachable!("unexpected float type for Rem: {:?}", ty),
                    };
                    let fref = self.module.declare_func_in_func(fid, self.builder.func);
                    let call = self.builder.ins().call(fref, &[lv, rv]);
                    self.builder.inst_results(call)[0]
                }
                BinaryOp::Eq => self.builder.ins().fcmp(FloatCC::Equal, lv, rv),
                BinaryOp::Ne => self.builder.ins().fcmp(FloatCC::NotEqual, lv, rv),
                BinaryOp::Lt => self.builder.ins().fcmp(FloatCC::LessThan, lv, rv),
                BinaryOp::Le => self.builder.ins().fcmp(FloatCC::LessThanOrEqual, lv, rv),
                BinaryOp::Gt => self.builder.ins().fcmp(FloatCC::GreaterThan, lv, rv),
                BinaryOp::Ge => self.builder.ins().fcmp(FloatCC::GreaterThanOrEqual, lv, rv),
                other => unreachable!("unsupported float binary op in Cranelift backend: {:?}", other),
            };
        }

        if self.overflow_checks
            && ty.is_integer()
            && matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul)
        {
            return self.lower_checked_int_op(op, ty, lv, rv);
        }

        let is_unsigned = ty.is_unsigned();
        match op {
            BinaryOp::Add => self.builder.ins().iadd(lv, rv),
            BinaryOp::Sub => self.builder.ins().isub(lv, rv),
            BinaryOp::Mul => self.builder.ins().imul(lv, rv),
            BinaryOp::Div => {
                if is_unsigned {
                    self.builder.ins().udiv(lv, rv)
                } else {
                    self.builder.ins().sdiv(lv, rv)
                }
            }
            BinaryOp::Rem => {
                if is_unsigned {
                    self.builder.ins().urem(lv, rv)
                } else {
                    self.builder.ins().srem(lv, rv)
                }
            }
            BinaryOp::BitAnd | BinaryOp::And => self.builder.ins().band(lv, rv),
            BinaryOp::BitOr | BinaryOp::Or => self.builder.ins().bor(lv, rv),
            BinaryOp::BitXor => self.builder.ins().bxor(lv, rv),
            BinaryOp::Shl => self.builder.ins().ishl(lv, rv),
            BinaryOp::Shr => {
                if is_unsigned {
                    self.builder.ins().ushr(lv, rv)
                } else {
                    self.builder.ins().sshr(lv, rv)
                }
            }
            BinaryOp::Eq => self.builder.ins().icmp(IntCC::Equal, lv, rv),
            BinaryOp::Ne => self.builder.ins().icmp(IntCC::NotEqual, lv, rv),
            BinaryOp::Lt => self.builder.ins().icmp(
                if is_unsigned {
                    IntCC::UnsignedLessThan
                } else {
                    IntCC::SignedLessThan
                },
                lv,
                rv,
            ),
            BinaryOp::Le => self.builder.ins().icmp(
                if is_unsigned {
                    IntCC::UnsignedLessThanOrEqual
                } else {
                    IntCC::SignedLessThanOrEqual
                },
                lv,
                rv,
            ),
            BinaryOp::Gt => self.builder.ins().icmp(
                if is_unsigned {
                    IntCC::UnsignedGreaterThan
                } else {
                    IntCC::SignedGreaterThan
                },
                lv,
                rv,
            ),
            BinaryOp::Ge => self.builder.ins().icmp(
                if is_unsigned {
                    IntCC::UnsignedGreaterThanOrEqual
                } else {
                    IntCC::SignedGreaterThanOrEqual
                },
                lv,
                rv,
            ),
        }
    }

    fn lower_cast(&mut self, val: Value, src: &Type, dst: &Type) -> Value {
        if src == dst {
            return val;
        }
        let int_bits = |t: &Type| -> u32 {
            match t {
                Type::I8 | Type::U8 => 8,
                Type::I16 | Type::U16 => 16,
                Type::I32 | Type::U32 => 32,
                Type::I64 | Type::U64 => 64,
                _ => 64,
            }
        };
        match (src, dst) {
            (a, b) if a.is_integer() && b.is_integer() => {
                let sw = int_bits(a);
                let dw = int_bits(b);
                let dst_clif = clif_scalar_type(dst, self.ptr_ty);
                if sw == dw {
                    val
                } else if sw > dw {
                    self.builder.ins().ireduce(dst_clif, val)
                } else if a.is_unsigned() {
                    self.builder.ins().uextend(dst_clif, val)
                } else {
                    self.builder.ins().sextend(dst_clif, val)
                }
            }
            (Type::F32, Type::F64) => self.builder.ins().fpromote(types::F64, val),
            (Type::F64, Type::F32) => self.builder.ins().fdemote(types::F32, val),
            (a, b) if a.is_integer() && b.is_float() => {
                let dst_clif = clif_scalar_type(dst, self.ptr_ty);
                if a.is_unsigned() {
                    self.builder.ins().fcvt_from_uint(dst_clif, val)
                } else {
                    self.builder.ins().fcvt_from_sint(dst_clif, val)
                }
            }
            (a, b) if a.is_float() && b.is_integer() => {
                let dst_clif = clif_scalar_type(dst, self.ptr_ty);
                match b {
                    Type::U8 | Type::U16 => {
                        let wide = self.builder.ins().fcvt_to_uint_sat(types::I32, val);
                        let max_imm = if matches!(b, Type::U8) { 255 } else { 65535 };
                        let max_val = self.builder.ins().iconst(types::I32, max_imm);
                        let clamped = self.builder.ins().umin(wide, max_val);
                        self.builder.ins().ireduce(dst_clif, clamped)
                    }
                    Type::I8 | Type::I16 => {
                        let wide = self.builder.ins().fcvt_to_sint_sat(types::I32, val);
                        let (min_imm, max_imm) = if matches!(b, Type::I8) {
                            (-128, 127)
                        } else {
                            (-32768, 32767)
                        };
                        let min_val = self.builder.ins().iconst(types::I32, min_imm);
                        let max_val = self.builder.ins().iconst(types::I32, max_imm);
                        let clamped_lo = self.builder.ins().smax(wide, min_val);
                        let clamped = self.builder.ins().smin(clamped_lo, max_val);
                        self.builder.ins().ireduce(dst_clif, clamped)
                    }
                    _ if b.is_unsigned() => self.builder.ins().fcvt_to_uint_sat(dst_clif, val),
                    _ => self.builder.ins().fcvt_to_sint_sat(dst_clif, val),
                }
            }
            (Type::Bool, b) if b.is_integer() => {
                let dst_clif = clif_scalar_type(dst, self.ptr_ty);
                if int_bits(b) == 8 {
                    val
                } else {
                    self.builder.ins().uextend(dst_clif, val)
                }
            }
            (a, Type::Bool) if a.is_integer() => {
                self.builder.ins().icmp_imm(IntCC::NotEqual, val, 0)
            }
            _ => val,
        }
    }

    fn lower_place_addr(&mut self, place: &Place) -> (Value, Type) {
        match place {
            Place::Local(lid) => {
                let addr = self
                    .builder
                    .ins()
                    .stack_addr(self.ptr_ty, self.local_slots[*lid], 0);
                (addr, self.func.locals[*lid].ty.clone())
            }
            Place::Static(_) => {
                let zero = self.builder.ins().iconst(self.ptr_ty, 0);
                (zero, Type::Unit)
            }
            Place::Deref(lid) => {
                let slot_addr = self
                    .builder
                    .ins()
                    .stack_addr(self.ptr_ty, self.local_slots[*lid], 0);
                let ptr = self
                    .builder
                    .ins()
                    .load(self.ptr_ty, MemFlags::trusted(), slot_addr, 0);
                let inner_ty = match &self.func.locals[*lid].ty {
                    Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                        (**inner).clone()
                    }
                    other => other.clone(),
                };
                (ptr, inner_ty)
            }
            Place::Field {
                base,
                struct_name,
                field,
                through_ptr,
            } => {
                let (mut base_addr, _) = self.lower_place_addr(base);
                if *through_ptr {
                    base_addr =
                        self.builder
                            .ins()
                            .load(self.ptr_ty, MemFlags::trusted(), base_addr, 0);
                }
                let sl = &self.mir.layouts[struct_name];
                let fl = sl
                    .fields
                    .iter()
                    .find(|f| f.name == *field)
                    .expect("struct field exists");
                let faddr = if fl.offset == 0 {
                    base_addr
                } else {
                    self.builder.ins().iadd_imm(base_addr, fl.offset as i64)
                };
                (faddr, fl.ty.clone())
            }
            Place::Index {
                base,
                index,
                through_ptr,
                ..
            } => {
                let (mut base_addr, base_ty) = self.lower_place_addr(base);
                if *through_ptr {
                    base_addr =
                        self.builder
                            .ins()
                            .load(self.ptr_ty, MemFlags::trusted(), base_addr, 0);
                }
                let arr_ty = match base_ty {
                    Type::Ref { inner, .. } | Type::Box(inner) => *inner,
                    other => other,
                };
                let elem_ty = match arr_ty {
                    Type::Array { elem, .. } => *elem,
                    other => other,
                };
                let elem_l = self.layout(&elem_ty);
                let stride = ((elem_l.size + elem_l.align - 1) & !(elem_l.align - 1)) as i64;
                let (mut idx_val, idx_ty) = self.lower_scalar_operand(index);
                if idx_ty == Type::I32 {
                    idx_val = self.builder.ins().sextend(types::I64, idx_val);
                }
                let byte_off = self.builder.ins().imul_imm(idx_val, stride);
                let elem_addr = self.builder.ins().iadd(base_addr, byte_off);
                (elem_addr, elem_ty)
            }
        }
    }

    fn lower_aggregate_addr(&mut self, op: &Operand) -> (Value, Type) {
        match op {
            Operand::Copy(place) => self.lower_place_addr(place),
            Operand::Move(lid) => {
                let addr = self
                    .builder
                    .ins()
                    .stack_addr(self.ptr_ty, self.local_slots[*lid], 0);
                (addr, self.func.locals[*lid].ty.clone())
            }
            _ => panic!("expected aggregate operand"),
        }
    }

    fn lower_scalar_operand(&mut self, op: &Operand) -> (Value, Type) {
        match op {
            Operand::ConstInt(v, ty) => {
                let cty = clif_scalar_type(ty, self.ptr_ty);
                (self.builder.ins().iconst(cty, *v), ty.clone())
            }
            Operand::ConstFloat(f, Type::F32) => {
                (self.builder.ins().f32const(*f as f32), Type::F32)
            }
            Operand::ConstFloat(f, _) => (self.builder.ins().f64const(*f), Type::F64),
            Operand::ConstBool(b) => (
                self.builder.ins().iconst(types::I8, if *b { 1 } else { 0 }),
                Type::Bool,
            ),
            Operand::ConstCStr(_) => (
                self.builder.ins().iconst(self.ptr_ty, 0),
                Type::RawPtr {
                    mutable: false,
                    inner: Box::new(Type::U8),
                },
            ),
            Operand::Unit | Operand::ConstStr(_) | Operand::FnAddr(_) => {
                (self.builder.ins().iconst(types::I8, 0), Type::Unit)
            }
            Operand::Copy(place) => {
                let (addr, ty) = self.lower_place_addr(place);
                let cty = clif_scalar_type(&ty, self.ptr_ty);
                let v = self
                    .builder
                    .ins()
                    .load(cty, MemFlags::trusted(), addr, 0);
                (v, ty)
            }
            Operand::Move(lid) => {
                let ty = self.func.locals[*lid].ty.clone();
                let addr = self
                    .builder
                    .ins()
                    .stack_addr(self.ptr_ty, self.local_slots[*lid], 0);
                let cty = clif_scalar_type(&ty, self.ptr_ty);
                let v = self
                    .builder
                    .ins()
                    .load(cty, MemFlags::trusted(), addr, 0);
                (v, ty)
            }
        }
    }
}

/// Compiles Ichor MIR directly to a native `x86_64` ELF relocatable object file (`.o`)
/// in memory using pure-Rust Cranelift (zero LLVM build dependencies).
pub fn compile_to_object(
    mir: &MirProgram,
    opt_level: u8,
    overflow_checks: bool,
) -> Result<Vec<u8>, Diagnostic> {
    let mut module = build_object_module(opt_level)?;
    compile_mir_into_module(mir, &mut module, overflow_checks, &[], false, None)?;
    let product = module.finish();
    product
        .emit()
        .map_err(|e| Diagnostic::error("E0429", format!("cranelift object emit error: {}", e), Span::dummy()))
}

/// Compiles a single Ichor module's MIR into a standalone relocatable object file (`.o`),
/// exporting functions defined in this module (`Linkage::Export`) and importing cross-module
/// callees (`Linkage::Import`) from `external_fns`.
pub fn compile_module_to_object(
    mir: &MirProgram,
    external_fns: &[ExternalFnSig],
    opt_level: u8,
    overflow_checks: bool,
) -> Result<Vec<u8>, Diagnostic> {
    let mut module = build_object_module(opt_level)?;
    compile_mir_into_module(mir, &mut module, overflow_checks, external_fns, true, None)?;
    let product = module.finish();
    product
        .emit()
        .map_err(|e| Diagnostic::error("E0429", format!("cranelift object emit error: {}", e), Span::dummy()))
}

/// Emits textual Cranelift IR (CLIF) for inspection via `--emit=clif`.
pub fn emit_clif_ir(mir: &MirProgram, opt_level: u8) -> Result<String, Diagnostic> {
    emit_clif_ir_with_options(mir, opt_level, opt_level == 0)
}

pub fn emit_clif_ir_with_options(
    mir: &MirProgram,
    opt_level: u8,
    overflow_checks: bool,
) -> Result<String, Diagnostic> {
    let mut module = build_object_module(opt_level)?;
    let mut dump = String::with_capacity(8192);
    compile_mir_into_module(mir, &mut module, overflow_checks, &[], false, Some(&mut dump))?;
    Ok(dump)
}

fn ensure_runtime_shim_object() -> Result<PathBuf, Diagnostic> {
    let cc = crate::linker::find_c_driver();
    let mut hash: u64 = 0xcbf29ce484222325;
    for chunk in [
        std::env::consts::ARCH.as_bytes(),
        std::env::consts::OS.as_bytes(),
        cc.as_bytes(),
        RUNTIME_SHIM_C.as_bytes(),
    ] {
        for &b in chunk {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let rt_obj = std::env::temp_dir().join(format!("ichor_cranelift_rt_{:016x}.o", hash));
    if rt_obj.exists() {
        return Ok(rt_obj);
    }

    let pid = std::process::id();
    let tid = format!("{:?}", std::thread::current().id());
    let unique = tid
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let tmp_c = std::env::temp_dir().join(format!("ichor_rt_{}_{}.c", pid, unique));
    let tmp_o = std::env::temp_dir().join(format!("ichor_rt_{}_{}.o", pid, unique));

    std::fs::write(&tmp_c, RUNTIME_SHIM_C).map_err(|e| {
        Diagnostic::error(
            "E0430",
            format!("failed to write Cranelift runtime shim C file: {}", e),
            Span::dummy(),
        )
    })?;

    let res = Command::new(cc)
        .arg("-O2")
        .arg("-fPIC")
        .arg("-c")
        .arg(&tmp_c)
        .arg("-o")
        .arg(&tmp_o)
        .output();
    let _ = std::fs::remove_file(&tmp_c);

    match res {
        Ok(out) if out.status.success() => {
            let _ = std::fs::rename(&tmp_o, &rt_obj);
            if rt_obj.exists() {
                Ok(rt_obj)
            } else {
                Ok(tmp_o)
            }
        }
        Ok(out) => Err(Diagnostic::error(
            "E0431",
            format!(
                "failed to compile Cranelift runtime shim: {}",
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0432",
            format!("failed to invoke `{}` for Cranelift runtime shim: {}", cc, e),
            Span::dummy(),
        )),
    }
}

/// Links one or more Cranelift `.o` object files together with the Cranelift runtime shim
/// (`rt_obj`) and optional cached `libichor_eco_rt.a` static library using the resolved native
/// linker (`mold`, `lld`, or system linker). Returns `link_us`.
pub fn link_objects_via_cranelift(
    obj_paths: &[PathBuf],
    output_path: &Path,
    resolved_linker: &crate::linker::ResolvedLinker,
) -> Result<u128, Diagnostic> {
    link_objects_via_cranelift_with_eco_and_options(
        obj_paths,
        output_path,
        resolved_linker,
        None,
        &crate::LinkOptions::default(),
    )
}

pub fn link_objects_via_cranelift_with_eco(
    obj_paths: &[PathBuf],
    output_path: &Path,
    resolved_linker: &crate::linker::ResolvedLinker,
    eco_static_lib: Option<&Path>,
) -> Result<u128, Diagnostic> {
    link_objects_via_cranelift_with_eco_and_options(
        obj_paths,
        output_path,
        resolved_linker,
        eco_static_lib,
        &crate::LinkOptions::default(),
    )
}

pub fn link_objects_via_cranelift_with_options(
    obj_paths: &[PathBuf],
    output_path: &Path,
    resolved_linker: &crate::linker::ResolvedLinker,
    link_options: &crate::LinkOptions,
) -> Result<u128, Diagnostic> {
    link_objects_via_cranelift_with_eco_and_options(
        obj_paths,
        output_path,
        resolved_linker,
        None,
        link_options,
    )
}

pub fn link_objects_via_cranelift_with_eco_and_options(
    obj_paths: &[PathBuf],
    output_path: &Path,
    resolved_linker: &crate::linker::ResolvedLinker,
    eco_static_lib: Option<&Path>,
    link_options: &crate::LinkOptions,
) -> Result<u128, Diagnostic> {
    link_objects_via_cranelift_with_eco_options_and_sanitizer(
        obj_paths,
        output_path,
        resolved_linker,
        eco_static_lib,
        link_options,
        crate::SanitizerMode::None,
    )
}

pub fn link_objects_via_cranelift_with_eco_options_and_sanitizer(
    obj_paths: &[PathBuf],
    output_path: &Path,
    resolved_linker: &crate::linker::ResolvedLinker,
    eco_static_lib: Option<&Path>,
    link_options: &crate::LinkOptions,
    sanitizer: crate::SanitizerMode,
) -> Result<u128, Diagnostic> {
    link_objects_via_cranelift_with_runtimes(
        obj_paths,
        output_path,
        resolved_linker,
        None,
        eco_static_lib,
        false,
        link_options,
        sanitizer,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn link_objects_via_cranelift_with_runtimes(
    obj_paths: &[PathBuf],
    output_path: &Path,
    resolved_linker: &crate::linker::ResolvedLinker,
    c_rt_obj: Option<&Path>,
    eco_static_lib: Option<&Path>,
    needs_pthread: bool,
    link_options: &crate::LinkOptions,
    sanitizer: crate::SanitizerMode,
) -> Result<u128, Diagnostic> {
    let rt_obj = ensure_runtime_shim_object()?;

    let link_start = std::time::Instant::now();
    let driver = crate::linker::find_link_driver(resolved_linker);
    let link_args =
        resolved_linker.build_driver_link_args(driver, crate::linker::default_link_threads());
    let mut cmd = Command::new(driver);
    for arg in &link_args {
        cmd.arg(arg);
    }
    for obj in obj_paths {
        cmd.arg(obj);
    }
    cmd.arg(&rt_obj);
    if let Some(crt) = c_rt_obj {
        cmd.arg(crt);
    }
    let mut has_lm = false;
    if let Some(eco_lib) = eco_static_lib {
        cmd.arg(eco_lib);
        if resolved_linker.platform != crate::linker::TargetPlatform::Windows {
            cmd.arg("-pthread");
        }
        for flag in resolved_linker.build_eco_link_args() {
            if flag == "-lm" {
                has_lm = true;
            }
            cmd.arg(flag);
        }
    }
    if needs_pthread && resolved_linker.platform != crate::linker::TargetPlatform::Windows {
        cmd.arg("-pthread");
    }
    if !has_lm && resolved_linker.platform != crate::linker::TargetPlatform::Windows {
        cmd.arg("-lm");
    }
    for flag in sanitizer.link_flags() {
        cmd.arg(flag);
    }
    link_options.apply_to_command(&mut cmd);
    let status = cmd.arg("-o").arg(output_path).output();
    let link_us = link_start.elapsed().as_micros();

    match status {
        Ok(out) if out.status.success() => Ok(link_us),
        Ok(out) => Err(Diagnostic::error(
            "E0434",
            format!(
                "Cranelift link failed ({} with {}): {}",
                driver,
                resolved_linker.display_name,
                String::from_utf8_lossy(&out.stderr)
            ),
            Span::dummy(),
        )),
        Err(e) => Err(Diagnostic::error(
            "E0435",
            format!("failed to invoke linker driver `{}`: {}", driver, e),
            Span::dummy(),
        )),
    }
}

/// Compiles Ichor MIR to a runnable `x86_64` ELF executable via Cranelift object emission
/// and fast native linking. Returns `(codegen_us, link_us)`.
pub fn compile_via_cranelift(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    resolved_linker: &crate::linker::ResolvedLinker,
) -> Result<(u128, u128), Diagnostic> {
    compile_via_cranelift_with_link_options(
        mir,
        output_path,
        opt_level,
        overflow_checks,
        resolved_linker,
        &crate::LinkOptions::default(),
        crate::SanitizerMode::None,
    )
}

pub fn compile_via_cranelift_with_link_options(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    overflow_checks: bool,
    resolved_linker: &crate::linker::ResolvedLinker,
    link_options: &crate::LinkOptions,
    sanitizer: crate::SanitizerMode,
) -> Result<(u128, u128), Diagnostic> {
    let codegen_start = std::time::Instant::now();
    let obj_bytes = compile_to_object(mir, opt_level, overflow_checks)?;
    let tmp_obj = output_path.with_extension("ichor.o");
    std::fs::write(&tmp_obj, &obj_bytes).map_err(|e| {
        Diagnostic::error(
            "E0433",
            format!("failed to write Cranelift object file: {}", e),
            Span::dummy(),
        )
    })?;

    let _rt_obj = ensure_runtime_shim_object()?;
    let eco_lib = if crate::c_backend::program_uses_eco_intrinsics(mir) {
        Some(crate::ecosystem_runtime_c::ensure_eco_runtime_static_lib(
            None,
            opt_level,
            &crate::TargetConfig::default(),
            sanitizer,
            resolved_linker.platform,
        )?)
    } else {
        None
    };
    let codegen_us = codegen_start.elapsed().as_micros();

    let res = link_objects_via_cranelift_with_eco_options_and_sanitizer(
        std::slice::from_ref(&tmp_obj),
        output_path,
        resolved_linker,
        eco_lib.as_deref(),
        link_options,
        sanitizer,
    );
    let _ = std::fs::remove_file(&tmp_obj);
    let link_us = res?;
    Ok((codegen_us, link_us))
}
