use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_mir::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{StructInfo, Type};

use crate::{LtoMode, PgoMode};

const TARGET_DATALAYOUT: &str =
    "e-m:e-p270:32:32-p271:32:32-p272:64:64-i64:64-i128:128-f80:128-n8:16:32:64-S128";
const TARGET_TRIPLE: &str = "x86_64-pc-linux-gnu";

/// Returns true if a type is passed/returned via pointer/sret in the uniform Ichor ABI.
pub(crate) fn is_aggregate(ty: &Type) -> bool {
    matches!(ty, Type::Struct(_) | Type::Array { .. })
}

/// Emits valid textual LLVM 18 IR (opaque pointers) with `noalias`, `noundef`,
/// `dereferenceable`, `inbounds`, and explicit loop vectorization metadata.
pub fn generate_llvm_ir(mir: &MirProgram) -> String {
    let mut out = String::with_capacity(16384);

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

    // External libc and LLVM intrinsic declarations
    out.push_str("declare i32 @printf(ptr noundef, ...)\n");
    out.push_str("declare noalias ptr @malloc(i64 noundef)\n");
    out.push_str("declare void @free(ptr noundef)\n");
    out.push_str("declare void @llvm.memcpy.p0.p0.i64(ptr noalias nocapture writeonly, ptr noalias nocapture readonly, i64, i1 immarg)\n\n");

    // Constant format strings for built-in print intrinsics
    out.push_str("@.fmt_i64 = private unnamed_addr constant [5 x i8] c\"%lld\\00\", align 1\n");
    out.push_str("@.fmt_i64_ln = private unnamed_addr constant [6 x i8] c\"%lld\\0A\\00\", align 1\n");
    out.push_str("@.fmt_f64 = private unnamed_addr constant [5 x i8] c\"%.6f\\00\", align 1\n");
    out.push_str("@.fmt_f64_ln = private unnamed_addr constant [6 x i8] c\"%.6f\\0A\\00\", align 1\n");
    out.push_str("@.fmt_str = private unnamed_addr constant [3 x i8] c\"%s\\00\", align 1\n");
    out.push_str("@.fmt_str_ln = private unnamed_addr constant [4 x i8] c\"%s\\0A\\00\", align 1\n");
    out.push_str("@.str_true = private unnamed_addr constant [5 x i8] c\"true\\00\", align 1\n");
    out.push_str("@.str_false = private unnamed_addr constant [6 x i8] c\"false\\00\", align 1\n\n");

    // Built-in print helper definitions
    emit_print_helpers(&mut out);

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

    // Emit user functions
    for func in &mir.functions {
        let mut emitter = FnEmitter {
            out: &mut out,
            mir,
            func,
            structs: &struct_map,
            fn_sigs: &fn_sigs,
            next_reg: 0,
        };
        emitter.emit_function();
    }

    // Emit C main entry point calling @ichor_fn_main
    if let Some(main_fn) = mir.functions.iter().find(|f| f.name == "main") {
        out.push_str("define i32 @main() nounwind {\nentry:\n");
        match &main_fn.return_type {
            Type::Unit => {
                out.push_str("  call void @ichor_fn_main()\n");
                out.push_str("  ret i32 0\n");
            }
            Type::I32 => {
                out.push_str("  %r = call i32 @ichor_fn_main()\n");
                out.push_str("  ret i32 %r\n");
            }
            Type::I64 | Type::U64 => {
                out.push_str("  %r = call i64 @ichor_fn_main()\n");
                out.push_str("  %r32 = trunc i64 %r to i32\n");
                out.push_str("  ret i32 %r32\n");
            }
            Type::Bool => {
                out.push_str("  %r = call i8 @ichor_fn_main()\n");
                out.push_str("  %r32 = zext i8 %r to i32\n");
                out.push_str("  ret i32 %r32\n");
            }
            _ => {
                out.push_str("  call void @ichor_fn_main()\n");
                out.push_str("  ret i32 0\n");
            }
        }
        out.push_str("}\n\n");
    }

    // Explicit LLVM loop vectorization metadata referenced by loop back-edges
    out.push_str("!0 = distinct !{!0, !1, !2, !3}\n");
    out.push_str("!1 = !{!\"llvm.loop.vectorize.enable\", i1 true}\n");
    out.push_str("!2 = !{!\"llvm.loop.interleave.count\", i32 4}\n");
    out.push_str("!3 = !{!\"llvm.loop.vectorize.width\", i32 4}\n");

    out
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
        Type::I64 | Type::U64 => "i64".into(),
        Type::I32 => "i32".into(),
        Type::F64 => "double".into(),
        Type::Bool | Type::Unit => "i8".into(),
        Type::Ref { .. } | Type::Box(_) => "ptr".into(),
        Type::Struct(name) => format!("%struct.{}", name),
        Type::Array { elem, len } => format!("[{} x {}]", (*len).max(1), llvm_type(elem)),
    }
}

fn format_llvm_f64(v: f64) -> String {
    // Emit exact IEEE-754 hex representation so LLVM parses every f64 bit-accurately
    let bits = v.to_bits();
    format!("0x{:016X}", bits)
}

struct FnEmitter<'a> {
    out: &'a mut String,
    mir: &'a MirProgram,
    func: &'a MirFunction,
    structs: &'a HashMap<String, StructInfo>,
    fn_sigs: &'a HashMap<String, (&'a [LocalId], &'a Type, Vec<Type>)>,
    next_reg: usize,
}

impl<'a> FnEmitter<'a> {
    fn fresh(&mut self) -> String {
        let id = self.next_reg;
        self.next_reg += 1;
        format!("%r{}", id)
    }

    fn layout(&self, ty: &Type) -> TypeLayout {
        layout_of(ty, &self.mir.layouts)
    }

    fn emit_function(&mut self) {
        let ret_is_agg = is_aggregate(&self.func.return_type);
        let ret_str = if self.func.return_type == Type::Unit || ret_is_agg {
            "void".to_string()
        } else {
            format!("noundef {}", llvm_type(&self.func.return_type))
        };

        let _ = write!(self.out, "define {} @ichor_fn_{}(", ret_str, self.func.name);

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
        self.out.push_str(") nounwind {\nentry:\n");

        // Allocate stack slots for all locals
        for decl in &self.func.locals {
            let l = self.layout(&decl.ty);
            let ll_ty = llvm_type(&decl.ty);
            let _ = writeln!(
                self.out,
                "  %_l{} = alloca {}, align {}",
                decl.id, ll_ty, l.align
            );
        }

        // Copy incoming parameters into local stack slots
        for &pid in &self.func.params {
            let decl = &self.func.locals[pid];
            let l = self.layout(&decl.ty);
            if is_aggregate(&decl.ty) {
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
            MirStmt::Drop(lid) => {
                let ty = self.func.locals[*lid].ty.clone();
                let ptr = format!("%_l{}", lid);
                self.emit_drop_ptr(&ptr, &ty);
            }
            MirStmt::Call { dest, callee, args } => {
                self.emit_call(*dest, callee, args);
            }
            MirStmt::Assign(place, rval) => {
                let (dst_ptr, dst_ty) = self.emit_place_ptr(place);
                self.emit_rvalue_into(&dst_ptr, &dst_ty, rval);
            }
        }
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
            _ => {}
        }
    }

    fn emit_call(&mut self, dest: Option<LocalId>, callee: &str, args: &[Operand]) {
        // Built-in print intrinsics
        let builtin = match callee {
            "print_i64" => Some(("@ichor_print_i64", "i64")),
            "println_i64" => Some(("@ichor_println_i64", "i64")),
            "print_f64" => Some(("@ichor_print_f64", "double")),
            "println_f64" => Some(("@ichor_println_f64", "double")),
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
                if is_aggregate(dst_ty) {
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
                let (v, ty) = self.emit_scalar_operand(inner);
                let res = self.fresh();
                match op {
                    UnaryOp::Neg => {
                        if ty == Type::F64 {
                            let _ = writeln!(self.out, "  {} = fneg reassoc contract double {}", res, v);
                        } else {
                            let _ = writeln!(self.out, "  {} = sub {} 0, {}", res, llvm_type(&ty), v);
                        }
                    }
                    UnaryOp::Not => {
                        let _ = writeln!(self.out, "  {} = xor i8 {}, 1", res, v);
                    }
                }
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
                let (lv, lty) = self.emit_scalar_operand(lhs);
                let (rv, _) = self.emit_scalar_operand(rhs);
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
                if is_aggregate(inner_ty) {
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
                let val_repr = if is_aggregate(elem_ty) {
                    let (p, _) = self.emit_aggregate_ptr(value);
                    p
                } else {
                    let (v, _) = self.emit_scalar_operand(value);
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
                if is_aggregate(elem_ty) {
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
        }
    }

    fn emit_binary_op(&mut self, op: BinaryOp, ty: &Type, lv: &str, rv: &str) -> String {
        let res = self.fresh();
        if *ty == Type::F64 {
            match op {
                BinaryOp::Add => {
                    let _ = writeln!(
                        self.out,
                        "  {} = fadd reassoc contract double {}, {}",
                        res, lv, rv
                    );
                    return res;
                }
                BinaryOp::Sub => {
                    let _ = writeln!(
                        self.out,
                        "  {} = fsub reassoc contract double {}, {}",
                        res, lv, rv
                    );
                    return res;
                }
                BinaryOp::Mul => {
                    let _ = writeln!(
                        self.out,
                        "  {} = fmul reassoc contract double {}, {}",
                        res, lv, rv
                    );
                    return res;
                }
                BinaryOp::Div => {
                    let _ = writeln!(self.out, "  {} = fdiv contract double {}, {}", res, lv, rv);
                    return res;
                }
                BinaryOp::Rem => {
                    let _ = writeln!(self.out, "  {} = frem double {}, {}", res, lv, rv);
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
                    let _ = writeln!(self.out, "  {} = fcmp {} double {}, {}", cmp, pred, lv, rv);
                    let _ = writeln!(self.out, "  {} = zext i1 {} to i8", res, cmp);
                    return res;
                }
                _ => {}
            }
        }

        let ll_ty = llvm_type(ty);
        let is_unsigned = *ty == Type::U64;
        match op {
            // Wrapping integer arithmetic (no nsw/nuw) to match Cranelift semantics exactly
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
        match (src, dst) {
            (Type::I64, Type::U64) | (Type::U64, Type::I64) => val.to_string(),
            (Type::I64 | Type::U64, Type::I32) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = trunc i64 {} to i32", r, val);
                r
            }
            (Type::I32, Type::I64 | Type::U64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = sext i32 {} to i64", r, val);
                r
            }
            (Type::I64, Type::F64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = sitofp i64 {} to double", r, val);
                r
            }
            (Type::I32, Type::F64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = sitofp i32 {} to double", r, val);
                r
            }
            (Type::U64, Type::F64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = uitofp i64 {} to double", r, val);
                r
            }
            (Type::F64, Type::I64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = fptosi double {} to i64", r, val);
                r
            }
            (Type::F64, Type::I32) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = fptosi double {} to i32", r, val);
                r
            }
            (Type::F64, Type::U64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = fptoui double {} to i64", r, val);
                r
            }
            (Type::Bool, Type::I64 | Type::U64) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = zext i8 {} to i64", r, val);
                r
            }
            (Type::Bool, Type::I32) => {
                let r = self.fresh();
                let _ = writeln!(self.out, "  {} = zext i8 {} to i32", r, val);
                r
            }
            (Type::I64 | Type::U64 | Type::I32, Type::Bool) => {
                let cmp = self.fresh();
                let r = self.fresh();
                let _ = writeln!(
                    self.out,
                    "  {} = icmp ne {} {}, 0",
                    cmp,
                    llvm_type(src),
                    val
                );
                let _ = writeln!(self.out, "  {} = zext i1 {} to i8", r, cmp);
                r
            }
            _ => val.to_string(),
        }
    }

    fn emit_place_ptr(&mut self, place: &Place) -> (String, Type) {
        match place {
            Place::Local(lid) => (format!("%_l{}", lid), self.func.locals[*lid].ty.clone()),
            Place::Deref(lid) => {
                let ptr_ty = self.func.locals[*lid].ty.clone();
                let inner_ty = match ptr_ty {
                    Type::Ref { inner, .. } | Type::Box(inner) => *inner,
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
                let (mut idx_val, idx_ty) = self.emit_scalar_operand(index);
                if idx_ty == Type::I32 {
                    let ext = self.fresh();
                    let _ = writeln!(self.out, "  {} = sext i32 {} to i64", ext, idx_val);
                    idx_val = ext;
                }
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
                    _ => format!("{}", v),
                };
                (s, ty.clone())
            }
            Operand::ConstFloat(f) => (format_llvm_f64(*f), Type::F64),
            Operand::ConstBool(b) => ((if *b { "1" } else { "0" }).to_string(), Type::Bool),
            Operand::Unit => ("0".to_string(), Type::Unit),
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
/// and invoking the host `clang` driver with `-O3`, `-march=native` (AVX2/FMA),
/// optional ThinLTO, and optional PGO flags.
pub fn compile_via_llvm(
    mir: &MirProgram,
    output_path: &Path,
    opt_level: u8,
    lto: LtoMode,
    pgo: &PgoMode,
) -> Result<(), Diagnostic> {
    let ll_ir = generate_llvm_ir(mir);
    let tmp_ll = output_path.with_extension("ichor.ll");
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

    let mut cmd = Command::new("clang");
    cmd.arg("-Wno-override-module").arg(opt_flag);

    if opt_level >= 3 {
        cmd.arg("-march=native").arg("-ffp-contract=fast");
    }

    if lto == LtoMode::Thin {
        cmd.arg("-flto=thin");
    }

    match pgo {
        PgoMode::None => {}
        PgoMode::Generate(dir) => {
            cmd.arg(format!("-fprofile-generate={}", dir.display()));
        }
        PgoMode::Use(path) => {
            cmd.arg(format!("-fprofile-use={}", path.display()));
        }
    }

    let status = cmd.arg("-o").arg(output_path).arg(&tmp_ll).output();
    let _ = std::fs::remove_file(&tmp_ll);

    match status {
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
}
