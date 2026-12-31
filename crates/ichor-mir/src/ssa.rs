use std::collections::{HashMap, VecDeque};

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_typeck::Type;

use crate::dom::DomTree;
use crate::opt::is_scalar_type;
use crate::{
    AliasMeta, BasicBlock, BlockId, LocalDecl, LocalId, MirFunction, MirStmt, Operand, Place,
    Rvalue, SimdOp, SimdReduceOp, Terminator,
};

pub(crate) type SsaVal = usize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SsaDef {
    Param(LocalId),
    Undef,
    Phi { block: BlockId, phi_idx: usize },
    Stmt { block: BlockId, stmt_idx: usize },
}

#[derive(Debug, Clone)]
pub(crate) struct SsaValInfo {
    pub(crate) orig_local: LocalId,
    pub(crate) ty: Type,
    pub(crate) def: SsaDef,
}

#[derive(Debug, Clone)]
pub(crate) enum SsaPlace {
    Local(LocalId),
    Static(String),
    Deref(LocalId),
    Field {
        base: Box<SsaPlace>,
        struct_name: String,
        field: String,
        through_ptr: bool,
    },
    Index {
        base: Box<SsaPlace>,
        index: Box<SsaOperand>,
        through_ptr: bool,
        array_len: Option<usize>,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum SsaOperand {
    Val(SsaVal),
    ConstInt(i64, Type),
    ConstFloat(f64, Type),
    ConstBool(bool),
    ConstStr(String),
    ConstCStr(String),
    FnAddr(String),
    Unit,
    Copy(SsaPlace),
    Move(LocalId),
}

#[derive(Debug, Clone)]
pub(crate) enum SsaSimdOp {
    Splat {
        value: SsaOperand,
        vec_ty: Type,
    },
    FromArray {
        array: SsaOperand,
        vec_ty: Type,
    },
    ToArray {
        vector: SsaOperand,
        vec_ty: Type,
    },
    Extract {
        vector: SsaOperand,
        lane: SsaOperand,
        vec_ty: Type,
    },
    Insert {
        vector: SsaOperand,
        lane: SsaOperand,
        value: SsaOperand,
        vec_ty: Type,
    },
    Fma {
        a: SsaOperand,
        b: SsaOperand,
        c: SsaOperand,
        vec_ty: Type,
    },
    Cmp {
        op: BinaryOp,
        lhs: SsaOperand,
        rhs: SsaOperand,
        vec_ty: Type,
    },
    Select {
        mask: SsaOperand,
        on_true: SsaOperand,
        on_false: SsaOperand,
        vec_ty: Type,
    },
    MaskAny {
        mask: SsaOperand,
        lanes: usize,
    },
    MaskAll {
        mask: SsaOperand,
        lanes: usize,
    },
    MaskBitmask {
        mask: SsaOperand,
        lanes: usize,
    },
    Reduce {
        op: SimdReduceOp,
        vector: SsaOperand,
        vec_ty: Type,
    },
    Shuffle {
        a: SsaOperand,
        b: SsaOperand,
        indices: Vec<i32>,
        vec_ty: Type,
    },
    Load {
        base_ptr: SsaOperand,
        offset: SsaOperand,
        arr_len: usize,
        vec_ty: Type,
    },
    MaskedLoad {
        base_ptr: SsaOperand,
        offset: SsaOperand,
        mask: SsaOperand,
        default: SsaOperand,
        arr_len: usize,
        vec_ty: Type,
    },
    CpuFeature(String),
}

#[derive(Debug, Clone)]
pub(crate) enum SsaRvalue {
    Use(SsaOperand),
    Unary(UnaryOp, SsaOperand),
    Binary(BinaryOp, SsaOperand, SsaOperand),
    Ref {
        mutable: bool,
        place: SsaPlace,
    },
    Cast(SsaOperand, Type),
    BoxNew {
        value: SsaOperand,
        inner_ty: Type,
    },
    StructInit {
        name: String,
        fields: Vec<(String, SsaOperand)>,
    },
    ArrayInit {
        elems: Vec<SsaOperand>,
        elem_ty: Type,
    },
    ArrayRepeat {
        value: SsaOperand,
        len: usize,
        elem_ty: Type,
    },
    SimdOp(Box<SsaSimdOp>),
}

#[derive(Debug, Clone)]
pub(crate) enum SsaAssignDest {
    Val(SsaVal),
    Place(SsaPlace),
}

#[derive(Debug, Clone)]
pub(crate) enum SsaCallDest {
    None,
    Val(SsaVal),
    Local(LocalId),
}

#[derive(Debug, Clone)]
pub(crate) enum SsaStmt {
    Assign(SsaAssignDest, SsaRvalue),
    Call {
        dest: SsaCallDest,
        callee: String,
        args: Vec<SsaOperand>,
    },
    CallIndirect {
        dest: SsaCallDest,
        callee: SsaOperand,
        args: Vec<SsaOperand>,
    },
    SimdStore {
        base_ptr: SsaOperand,
        offset: SsaOperand,
        mask: Option<SsaOperand>,
        value: SsaOperand,
        arr_len: usize,
        vec_ty: Type,
    },
    BoundsCheck {
        index: SsaOperand,
        len: usize,
    },
    Drop {
        place: SsaPlace,
        ty: Type,
        shallow: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum SsaTerminator {
    Goto(BlockId),
    Branch {
        cond: SsaOperand,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Return(Option<SsaOperand>),
    Unreachable,
    Trap,
}

#[derive(Debug, Clone)]
pub(crate) struct SsaPhi {
    pub(crate) dest: SsaVal,
    pub(crate) orig_local: LocalId,
    pub(crate) args: Vec<(BlockId, SsaOperand)>,
    pub(crate) removed: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SsaBlock {
    #[allow(dead_code)]
    pub(crate) id: BlockId,
    pub(crate) phis: Vec<SsaPhi>,
    pub(crate) stmts: Vec<SsaStmt>,
    pub(crate) terminator: SsaTerminator,
    pub(crate) is_loop_header: bool,
    pub(crate) loop_latch_target: Option<BlockId>,
}

#[derive(Debug, Clone)]
pub(crate) struct SsaFunction {
    pub(crate) vals: Vec<SsaValInfo>,
    pub(crate) blocks: Vec<SsaBlock>,
    #[allow(dead_code)]
    pub(crate) promotable: Vec<bool>,
}

impl SsaFunction {
    pub(crate) fn compute_dom_tree(&self) -> DomTree {
        let n = self.blocks.len();
        let mut succs = vec![Vec::new(); n];
        for (idx, bb) in self.blocks.iter().enumerate() {
            match bb.terminator {
                SsaTerminator::Goto(t) => {
                    if t < n {
                        succs[idx].push(t);
                    }
                }
                SsaTerminator::Branch {
                    then_bb, else_bb, ..
                } => {
                    if then_bb < n {
                        succs[idx].push(then_bb);
                    }
                    if else_bb < n && else_bb != then_bb {
                        succs[idx].push(else_bb);
                    }
                }
                SsaTerminator::Return(_) | SsaTerminator::Unreachable | SsaTerminator::Trap => {}
            }
        }
        DomTree::from_succs(n, succs)
    }

    pub(crate) fn operand_type(&self, op: &SsaOperand, locals: &[LocalDecl]) -> Option<Type> {
        match op {
            SsaOperand::Val(v) => self.vals.get(*v).map(|info| info.ty.clone()),
            SsaOperand::ConstInt(_, ty) | SsaOperand::ConstFloat(_, ty) => Some(ty.clone()),
            SsaOperand::ConstBool(_) => Some(Type::Bool),
            SsaOperand::ConstStr(_) => Some(Type::RawPtr {
                mutable: false,
                inner: Box::new(Type::U8),
            }),
            SsaOperand::Unit => Some(Type::Unit),
            SsaOperand::Copy(SsaPlace::Local(lid)) | SsaOperand::Move(lid) => {
                locals.get(*lid).map(|d| d.ty.clone())
            }
            _ => None,
        }
    }
}

/// Visits every `SsaOperand` inside an `SsaPlace`.
pub(crate) fn for_each_place_operand(place: &SsaPlace, f: &mut impl FnMut(&SsaOperand)) {
    match place {
        SsaPlace::Local(_) | SsaPlace::Static(_) | SsaPlace::Deref(_) => {}
        SsaPlace::Field { base, .. } => for_each_place_operand(base, f),
        SsaPlace::Index { base, index, .. } => {
            for_each_place_operand(base, f);
            f(index);
        }
    }
}

pub(crate) fn for_each_place_operand_mut(place: &mut SsaPlace, f: &mut impl FnMut(&mut SsaOperand)) {
    match place {
        SsaPlace::Local(_) | SsaPlace::Static(_) | SsaPlace::Deref(_) => {}
        SsaPlace::Field { base, .. } => for_each_place_operand_mut(base, f),
        SsaPlace::Index { base, index, .. } => {
            for_each_place_operand_mut(base, f);
            f(index);
        }
    }
}

pub(crate) fn for_each_simd_operand(sop: &SsaSimdOp, f: &mut impl FnMut(&SsaOperand)) {
    match sop {
        SsaSimdOp::Splat { value, .. } => f(value),
        SsaSimdOp::FromArray { array, .. } => f(array),
        SsaSimdOp::ToArray { vector, .. } => f(vector),
        SsaSimdOp::Extract { vector, lane, .. } => {
            f(vector);
            f(lane);
        }
        SsaSimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            f(vector);
            f(lane);
            f(value);
        }
        SsaSimdOp::Fma { a, b, c, .. } => {
            f(a);
            f(b);
            f(c);
        }
        SsaSimdOp::Cmp { lhs, rhs, .. } => {
            f(lhs);
            f(rhs);
        }
        SsaSimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            f(mask);
            f(on_true);
            f(on_false);
        }
        SsaSimdOp::MaskAny { mask, .. }
        | SsaSimdOp::MaskAll { mask, .. }
        | SsaSimdOp::MaskBitmask { mask, .. } => f(mask),
        SsaSimdOp::Reduce { vector, .. } => f(vector),
        SsaSimdOp::Shuffle { a, b, .. } => {
            f(a);
            f(b);
        }
        SsaSimdOp::Load {
            base_ptr, offset, ..
        } => {
            f(base_ptr);
            f(offset);
        }
        SsaSimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            f(base_ptr);
            f(offset);
            f(mask);
            f(default);
        }
        SsaSimdOp::CpuFeature(_) => {}
    }
}

pub(crate) fn for_each_simd_operand_mut(sop: &mut SsaSimdOp, f: &mut impl FnMut(&mut SsaOperand)) {
    match sop {
        SsaSimdOp::Splat { value, .. } => f(value),
        SsaSimdOp::FromArray { array, .. } => f(array),
        SsaSimdOp::ToArray { vector, .. } => f(vector),
        SsaSimdOp::Extract { vector, lane, .. } => {
            f(vector);
            f(lane);
        }
        SsaSimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            f(vector);
            f(lane);
            f(value);
        }
        SsaSimdOp::Fma { a, b, c, .. } => {
            f(a);
            f(b);
            f(c);
        }
        SsaSimdOp::Cmp { lhs, rhs, .. } => {
            f(lhs);
            f(rhs);
        }
        SsaSimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            f(mask);
            f(on_true);
            f(on_false);
        }
        SsaSimdOp::MaskAny { mask, .. }
        | SsaSimdOp::MaskAll { mask, .. }
        | SsaSimdOp::MaskBitmask { mask, .. } => f(mask),
        SsaSimdOp::Reduce { vector, .. } => f(vector),
        SsaSimdOp::Shuffle { a, b, .. } => {
            f(a);
            f(b);
        }
        SsaSimdOp::Load {
            base_ptr, offset, ..
        } => {
            f(base_ptr);
            f(offset);
        }
        SsaSimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            f(base_ptr);
            f(offset);
            f(mask);
            f(default);
        }
        SsaSimdOp::CpuFeature(_) => {}
    }
}

pub(crate) fn for_each_rvalue_operand(rval: &SsaRvalue, f: &mut impl FnMut(&SsaOperand)) {
    match rval {
        SsaRvalue::Use(op)
        | SsaRvalue::Unary(_, op)
        | SsaRvalue::Cast(op, _)
        | SsaRvalue::BoxNew { value: op, .. }
        | SsaRvalue::ArrayRepeat { value: op, .. } => f(op),
        SsaRvalue::Binary(_, l, r) => {
            f(l);
            f(r);
        }
        SsaRvalue::Ref { place, .. } => for_each_place_operand(place, f),
        SsaRvalue::StructInit { fields, .. } => {
            for (_, op) in fields {
                f(op);
            }
        }
        SsaRvalue::ArrayInit { elems, .. } => {
            for op in elems {
                f(op);
            }
        }
        SsaRvalue::SimdOp(sop) => for_each_simd_operand(sop, f),
    }
}

pub(crate) fn for_each_rvalue_operand_mut(
    rval: &mut SsaRvalue,
    f: &mut impl FnMut(&mut SsaOperand),
) {
    match rval {
        SsaRvalue::Use(op)
        | SsaRvalue::Unary(_, op)
        | SsaRvalue::Cast(op, _)
        | SsaRvalue::BoxNew { value: op, .. }
        | SsaRvalue::ArrayRepeat { value: op, .. } => f(op),
        SsaRvalue::Binary(_, l, r) => {
            f(l);
            f(r);
        }
        SsaRvalue::Ref { place, .. } => for_each_place_operand_mut(place, f),
        SsaRvalue::StructInit { fields, .. } => {
            for (_, op) in fields {
                f(op);
            }
        }
        SsaRvalue::ArrayInit { elems, .. } => {
            for op in elems {
                f(op);
            }
        }
        SsaRvalue::SimdOp(sop) => for_each_simd_operand_mut(sop, f),
    }
}

pub(crate) fn for_each_stmt_operand(stmt: &SsaStmt, f: &mut impl FnMut(&SsaOperand)) {
    match stmt {
        SsaStmt::Assign(dest, rval) => {
            if let SsaAssignDest::Place(p) = dest {
                for_each_place_operand(p, f);
            }
            for_each_rvalue_operand(rval, f);
        }
        SsaStmt::Call { args, .. } => {
            for a in args {
                f(a);
            }
        }
        SsaStmt::CallIndirect { callee, args, .. } => {
            f(callee);
            for a in args {
                f(a);
            }
        }
        SsaStmt::SimdStore {
            base_ptr,
            offset,
            mask,
            value,
            ..
        } => {
            f(base_ptr);
            f(offset);
            if let Some(m) = mask {
                f(m);
            }
            f(value);
        }
        SsaStmt::BoundsCheck { index, .. } => f(index),
        SsaStmt::Drop { place, .. } => for_each_place_operand(place, f),
    }
}

pub(crate) fn for_each_stmt_operand_mut(stmt: &mut SsaStmt, f: &mut impl FnMut(&mut SsaOperand)) {
    match stmt {
        SsaStmt::Assign(dest, rval) => {
            if let SsaAssignDest::Place(p) = dest {
                for_each_place_operand_mut(p, f);
            }
            for_each_rvalue_operand_mut(rval, f);
        }
        SsaStmt::Call { args, .. } => {
            for a in args {
                f(a);
            }
        }
        SsaStmt::CallIndirect { callee, args, .. } => {
            f(callee);
            for a in args {
                f(a);
            }
        }
        SsaStmt::SimdStore {
            base_ptr,
            offset,
            mask,
            value,
            ..
        } => {
            f(base_ptr);
            f(offset);
            if let Some(m) = mask {
                f(m);
            }
            f(value);
        }
        SsaStmt::BoundsCheck { index, .. } => f(index),
        SsaStmt::Drop { place, .. } => for_each_place_operand_mut(place, f),
    }
}

pub(crate) fn for_each_term_operand(term: &SsaTerminator, f: &mut impl FnMut(&SsaOperand)) {
    match term {
        SsaTerminator::Branch { cond, .. } => f(cond),
        SsaTerminator::Return(Some(op)) => f(op),
        _ => {}
    }
}

pub(crate) fn for_each_term_operand_mut(
    term: &mut SsaTerminator,
    f: &mut impl FnMut(&mut SsaOperand),
) {
    match term {
        SsaTerminator::Branch { cond, .. } => f(cond),
        SsaTerminator::Return(Some(op)) => f(op),
        _ => {}
    }
}

/// Visits every `SsaVal` directly read by an `SsaOperand` (including nested `Place::Index` indices).
pub(crate) fn visit_operand_vals(op: &SsaOperand, f: &mut impl FnMut(SsaVal)) {
    match op {
        SsaOperand::Val(v) => f(*v),
        SsaOperand::Copy(p) => for_each_place_operand(p, &mut |inner| visit_operand_vals(inner, f)),
        _ => {}
    }
}

/// Applies `rewrite` recursively to `op` and any nested `Place::Index` index operands.
pub(crate) fn rewrite_operand(op: &mut SsaOperand, f: &mut impl FnMut(&mut SsaOperand) -> bool) -> bool {
    let mut changed = false;
    if let SsaOperand::Copy(p) = op {
        for_each_place_operand_mut(p, &mut |inner| {
            if rewrite_operand(inner, f) {
                changed = true;
            }
        });
    }
    if f(op) {
        changed = true;
    }
    changed
}

fn mark_non_promotable_place(place: &Place, promotable: &mut [bool], is_projected: bool) {
    match place {
        Place::Local(lid) => {
            if is_projected && *lid < promotable.len() {
                promotable[*lid] = false;
            }
        }
        Place::Static(_) => {}
        Place::Deref(lid) => {
            if *lid < promotable.len() {
                promotable[*lid] = false;
            }
        }
        Place::Field { base, .. } => mark_non_promotable_place(base, promotable, true),
        Place::Index { base, index, .. } => {
            mark_non_promotable_place(base, promotable, true);
            mark_non_promotable_operand(index, promotable);
        }
    }
}

fn mark_non_promotable_operand(op: &Operand, promotable: &mut [bool]) {
    if let Operand::Copy(p) = op {
        mark_non_promotable_place(p, promotable, false);
    }
}

fn mark_non_promotable_simd(sop: &SimdOp, promotable: &mut [bool]) {
    match sop {
        SimdOp::Splat { value, .. } => mark_non_promotable_operand(value, promotable),
        SimdOp::FromArray { array, .. } => mark_non_promotable_operand(array, promotable),
        SimdOp::ToArray { vector, .. } => mark_non_promotable_operand(vector, promotable),
        SimdOp::Extract { vector, lane, .. } => {
            mark_non_promotable_operand(vector, promotable);
            mark_non_promotable_operand(lane, promotable);
        }
        SimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            mark_non_promotable_operand(vector, promotable);
            mark_non_promotable_operand(lane, promotable);
            mark_non_promotable_operand(value, promotable);
        }
        SimdOp::Fma { a, b, c, .. } => {
            mark_non_promotable_operand(a, promotable);
            mark_non_promotable_operand(b, promotable);
            mark_non_promotable_operand(c, promotable);
        }
        SimdOp::Cmp { lhs, rhs, .. } => {
            mark_non_promotable_operand(lhs, promotable);
            mark_non_promotable_operand(rhs, promotable);
        }
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            mark_non_promotable_operand(mask, promotable);
            mark_non_promotable_operand(on_true, promotable);
            mark_non_promotable_operand(on_false, promotable);
        }
        SimdOp::MaskAny { mask, .. }
        | SimdOp::MaskAll { mask, .. }
        | SimdOp::MaskBitmask { mask, .. } => mark_non_promotable_operand(mask, promotable),
        SimdOp::Reduce { vector, .. } => mark_non_promotable_operand(vector, promotable),
        SimdOp::Shuffle { a, b, .. } => {
            mark_non_promotable_operand(a, promotable);
            mark_non_promotable_operand(b, promotable);
        }
        SimdOp::Load {
            base_ptr, offset, ..
        } => {
            mark_non_promotable_operand(base_ptr, promotable);
            mark_non_promotable_operand(offset, promotable);
        }
        SimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            mark_non_promotable_operand(base_ptr, promotable);
            mark_non_promotable_operand(offset, promotable);
            mark_non_promotable_operand(mask, promotable);
            mark_non_promotable_operand(default, promotable);
        }
        SimdOp::CpuFeature(_) => {}
    }
}

/// Determines which locals are safe to promote to internal virtual SSA form.
pub(crate) fn compute_promotable(func: &MirFunction, addr_taken: &[bool]) -> Vec<bool> {
    let mut promotable: Vec<bool> = func
        .locals
        .iter()
        .enumerate()
        .map(|(lid, decl)| {
            !addr_taken.get(lid).copied().unwrap_or(true)
                && decl.ty.is_copy()
                && is_scalar_type(&decl.ty)
        })
        .collect();

    for bb in &func.blocks {
        for stmt in &bb.stmts {
            match stmt {
                MirStmt::Assign(place, rval) => {
                    mark_non_promotable_place(place, &mut promotable, false);
                    match rval {
                        Rvalue::Use(op)
                        | Rvalue::Unary(_, op)
                        | Rvalue::Cast(op, _)
                        | Rvalue::BoxNew { value: op, .. }
                        | Rvalue::ArrayRepeat { value: op, .. } => {
                            mark_non_promotable_operand(op, &mut promotable);
                        }
                        Rvalue::Binary(_, l, r) => {
                            mark_non_promotable_operand(l, &mut promotable);
                            mark_non_promotable_operand(r, &mut promotable);
                        }
                        Rvalue::Ref { place: rp, .. } => {
                            mark_non_promotable_place(rp, &mut promotable, true);
                        }
                        Rvalue::StructInit { fields, .. } => {
                            for (_, op) in fields {
                                mark_non_promotable_operand(op, &mut promotable);
                            }
                        }
                        Rvalue::ArrayInit { elems, .. } => {
                            for op in elems {
                                mark_non_promotable_operand(op, &mut promotable);
                            }
                        }
                        Rvalue::SimdOp(sop) => mark_non_promotable_simd(sop, &mut promotable),
                    }
                }
                MirStmt::Call { args, .. } => {
                    for a in args {
                        mark_non_promotable_operand(a, &mut promotable);
                    }
                }
                MirStmt::CallIndirect { callee, args, .. } => {
                    mark_non_promotable_operand(callee, &mut promotable);
                    for a in args {
                        mark_non_promotable_operand(a, &mut promotable);
                    }
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    ..
                } => {
                    mark_non_promotable_operand(base_ptr, &mut promotable);
                    mark_non_promotable_operand(offset, &mut promotable);
                    if let Some(m) = mask {
                        mark_non_promotable_operand(m, &mut promotable);
                    }
                    mark_non_promotable_operand(value, &mut promotable);
                }
                MirStmt::BoundsCheck { index, .. } => {
                    mark_non_promotable_operand(index, &mut promotable);
                }
                MirStmt::Drop { place, .. } => {
                    mark_non_promotable_place(place, &mut promotable, true);
                }
            }
        }
        match &bb.terminator {
            Terminator::Branch { cond, .. } => mark_non_promotable_operand(cond, &mut promotable),
            Terminator::Return(Some(op)) => mark_non_promotable_operand(op, &mut promotable),
            _ => {}
        }
    }

    promotable
}

fn visit_place_promotable_reads(place: &Place, f: &mut impl FnMut(LocalId)) {
    match place {
        Place::Local(_) | Place::Static(_) | Place::Deref(_) => {}
        Place::Field { base, .. } => visit_place_promotable_reads(base, f),
        Place::Index { base, index, .. } => {
            visit_place_promotable_reads(base, f);
            visit_operand_promotable_reads(index, f);
        }
    }
}

fn visit_operand_promotable_reads(op: &Operand, f: &mut impl FnMut(LocalId)) {
    match op {
        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => f(*lid),
        Operand::Copy(place) => visit_place_promotable_reads(place, f),
        Operand::ConstInt(_, _)
        | Operand::ConstFloat(_, _)
        | Operand::ConstBool(_)
        | Operand::ConstStr(_)
        | Operand::ConstCStr(_)
        | Operand::FnAddr(_)
        | Operand::Unit => {}
    }
}

fn visit_simd_promotable_reads(sop: &SimdOp, f: &mut impl FnMut(LocalId)) {
    match sop {
        SimdOp::Splat { value, .. } => visit_operand_promotable_reads(value, f),
        SimdOp::FromArray { array, .. } => visit_operand_promotable_reads(array, f),
        SimdOp::ToArray { vector, .. } => visit_operand_promotable_reads(vector, f),
        SimdOp::Extract { vector, lane, .. } => {
            visit_operand_promotable_reads(vector, f);
            visit_operand_promotable_reads(lane, f);
        }
        SimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            visit_operand_promotable_reads(vector, f);
            visit_operand_promotable_reads(lane, f);
            visit_operand_promotable_reads(value, f);
        }
        SimdOp::Fma { a, b, c, .. } => {
            visit_operand_promotable_reads(a, f);
            visit_operand_promotable_reads(b, f);
            visit_operand_promotable_reads(c, f);
        }
        SimdOp::Cmp { lhs, rhs, .. } => {
            visit_operand_promotable_reads(lhs, f);
            visit_operand_promotable_reads(rhs, f);
        }
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            visit_operand_promotable_reads(mask, f);
            visit_operand_promotable_reads(on_true, f);
            visit_operand_promotable_reads(on_false, f);
        }
        SimdOp::MaskAny { mask, .. }
        | SimdOp::MaskAll { mask, .. }
        | SimdOp::MaskBitmask { mask, .. } => visit_operand_promotable_reads(mask, f),
        SimdOp::Reduce { vector, .. } => visit_operand_promotable_reads(vector, f),
        SimdOp::Shuffle { a, b, .. } => {
            visit_operand_promotable_reads(a, f);
            visit_operand_promotable_reads(b, f);
        }
        SimdOp::Load {
            base_ptr, offset, ..
        } => {
            visit_operand_promotable_reads(base_ptr, f);
            visit_operand_promotable_reads(offset, f);
        }
        SimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            visit_operand_promotable_reads(base_ptr, f);
            visit_operand_promotable_reads(offset, f);
            visit_operand_promotable_reads(mask, f);
            visit_operand_promotable_reads(default, f);
        }
        SimdOp::CpuFeature(_) => {}
    }
}

fn visit_rvalue_promotable_reads(rval: &Rvalue, f: &mut impl FnMut(LocalId)) {
    match rval {
        Rvalue::Use(op)
        | Rvalue::Unary(_, op)
        | Rvalue::Cast(op, _)
        | Rvalue::BoxNew { value: op, .. }
        | Rvalue::ArrayRepeat { value: op, .. } => visit_operand_promotable_reads(op, f),
        Rvalue::Binary(_, l, r) => {
            visit_operand_promotable_reads(l, f);
            visit_operand_promotable_reads(r, f);
        }
        Rvalue::Ref { place, .. } => visit_place_promotable_reads(place, f),
        Rvalue::StructInit { fields, .. } => {
            for (_, op) in fields {
                visit_operand_promotable_reads(op, f);
            }
        }
        Rvalue::ArrayInit { elems, .. } => {
            for op in elems {
                visit_operand_promotable_reads(op, f);
            }
        }
        Rvalue::SimdOp(sop) => visit_simd_promotable_reads(sop, f),
    }
}

/// Converts a `MirFunction` into internal virtual SSA form using pruned dominator frontiers.
pub(crate) fn construct_ssa(func: &MirFunction, addr_taken: &[bool]) -> (SsaFunction, DomTree) {
    let dom = DomTree::from_mir(func);
    let promotable = compute_promotable(func, addr_taken);
    let num_locals = func.locals.len();
    let num_blocks = func.blocks.len();

    // 1. Collect definition blocks and upward-exposed uses per reachable block using epoch stamps.
    let mut def_blocks: Vec<Vec<BlockId>> = vec![Vec::new(); num_locals];
    let mut ue_locals_in_block: Vec<Vec<LocalId>> = vec![Vec::new(); num_blocks];
    let mut non_local = vec![false; num_locals];
    let mut def_stamp = vec![0u32; num_locals];
    let mut ue_stamp = vec![0u32; num_locals];
    let mut block_epoch: u32 = 0;

    for &b in &dom.rpo {
        block_epoch = block_epoch.wrapping_add(1);
        if block_epoch == 0 {
            def_stamp.fill(0);
            ue_stamp.fill(0);
            block_epoch = 1;
        }

        for stmt in &func.blocks[b].stmts {
            {
                let mut record_read = |lid: LocalId| {
                    if lid < num_locals
                        && promotable[lid]
                        && def_stamp[lid] != block_epoch
                        && ue_stamp[lid] != block_epoch
                    {
                        ue_stamp[lid] = block_epoch;
                        non_local[lid] = true;
                        ue_locals_in_block[b].push(lid);
                    }
                };
                match stmt {
                    MirStmt::Assign(place, rval) => {
                        visit_rvalue_promotable_reads(rval, &mut record_read);
                        visit_place_promotable_reads(place, &mut record_read);
                    }
                    MirStmt::Call { args, .. } => {
                        for arg in args {
                            visit_operand_promotable_reads(arg, &mut record_read);
                        }
                    }
                    MirStmt::CallIndirect { callee, args, .. } => {
                        visit_operand_promotable_reads(callee, &mut record_read);
                        for arg in args {
                            visit_operand_promotable_reads(arg, &mut record_read);
                        }
                    }
                    MirStmt::SimdStore {
                        base_ptr,
                        offset,
                        mask,
                        value,
                        ..
                    } => {
                        visit_operand_promotable_reads(base_ptr, &mut record_read);
                        visit_operand_promotable_reads(offset, &mut record_read);
                        if let Some(m) = mask {
                            visit_operand_promotable_reads(m, &mut record_read);
                        }
                        visit_operand_promotable_reads(value, &mut record_read);
                    }
                    MirStmt::BoundsCheck { index, .. } => {
                        visit_operand_promotable_reads(index, &mut record_read);
                    }
                    MirStmt::Drop { place, .. } => {
                        visit_place_promotable_reads(place, &mut record_read);
                    }
                }
            }

            let def_lid = match stmt {
                MirStmt::Assign(Place::Local(lid), _) => Some(*lid),
                MirStmt::Call { dest: Some(lid), .. }
                | MirStmt::CallIndirect {
                    dest: Some(lid), ..
                } => Some(*lid),
                _ => None,
            };
            if let Some(lid) = def_lid {
                if lid < num_locals && promotable[lid] && def_stamp[lid] != block_epoch {
                    def_stamp[lid] = block_epoch;
                    def_blocks[lid].push(b);
                }
            }
        }

        let mut record_term_read = |lid: LocalId| {
            if lid < num_locals
                && promotable[lid]
                && def_stamp[lid] != block_epoch
                && ue_stamp[lid] != block_epoch
            {
                ue_stamp[lid] = block_epoch;
                non_local[lid] = true;
                ue_locals_in_block[b].push(lid);
            }
        };
        match &func.blocks[b].terminator {
            Terminator::Branch { cond, .. } => {
                visit_operand_promotable_reads(cond, &mut record_term_read);
            }
            Terminator::Return(Some(op)) => {
                visit_operand_promotable_reads(op, &mut record_term_read);
            }
            Terminator::Goto(_)
            | Terminator::Return(None)
            | Terminator::Unreachable
            | Terminator::Trap => {}
        }
    }

    // 2. Place pruned phi nodes using Iterated Dominance Frontier (IDF) with reusable epoch buffers.
    // Only locals that are promotable, defined in at least one reachable block, and upward-exposed
    // in at least one reachable block can ever need a live phi node.
    let mut candidates: Vec<LocalId> = Vec::new();
    let mut local_to_cand: Vec<Option<usize>> = vec![None; num_locals];
    for lid in 0..num_locals {
        if promotable[lid] && non_local[lid] && !def_blocks[lid].is_empty() {
            local_to_cand[lid] = Some(candidates.len());
            candidates.push(lid);
        }
    }

    let mut phi_locals_in_block: Vec<Vec<LocalId>> = vec![Vec::new(); num_blocks];
    if !candidates.is_empty() {
        let words = candidates.len().div_ceil(64);
        let mut ue_bits = vec![0u64; num_blocks * words];
        let mut kill_bits = vec![0u64; num_blocks * words];

        for &b in &dom.rpo {
            let base = b * words;
            for &lid in &ue_locals_in_block[b] {
                if let Some(cidx) = local_to_cand[lid] {
                    ue_bits[base + (cidx / 64)] |= 1u64 << (cidx % 64);
                }
            }
        }
        for (cidx, &lid) in candidates.iter().enumerate() {
            let word = cidx / 64;
            let mask = 1u64 << (cidx % 64);
            for &b in &def_blocks[lid] {
                kill_bits[b * words + word] |= mask;
            }
        }

        // Backward dataflow for block-entry liveness (`live_in`).
        let mut live_in = ue_bits.clone();
        let mut liveness_changed = true;
        while liveness_changed {
            liveness_changed = false;
            for &b in dom.rpo.iter().rev() {
                let b_base = b * words;
                for w in 0..words {
                    let mut out_w = 0u64;
                    for &s in &dom.succs[b] {
                        out_w |= live_in[s * words + w];
                    }
                    let new_in = ue_bits[b_base + w] | (out_w & !kill_bits[b_base + w]);
                    if new_in != live_in[b_base + w] {
                        live_in[b_base + w] = new_in;
                        liveness_changed = true;
                    }
                }
            }
        }

        let mut has_phi_stamp = vec![0u32; num_blocks];
        let mut in_worklist_stamp = vec![0u32; num_blocks];
        let mut worklist = VecDeque::new();
        let mut epoch: u32 = 0;

        for (cidx, &lid) in candidates.iter().enumerate() {
            epoch = epoch.wrapping_add(1);
            if epoch == 0 {
                has_phi_stamp.fill(0);
                in_worklist_stamp.fill(0);
                epoch = 1;
            }
            let word = cidx / 64;
            let mask = 1u64 << (cidx % 64);

            worklist.clear();
            for &b in &def_blocks[lid] {
                in_worklist_stamp[b] = epoch;
                worklist.push_back(b);
            }
            while let Some(b) = worklist.pop_front() {
                for &df in &dom.frontiers[b] {
                    if has_phi_stamp[df] != epoch && (live_in[df * words + word] & mask) != 0 {
                        has_phi_stamp[df] = epoch;
                        phi_locals_in_block[df].push(lid);
                        if in_worklist_stamp[df] != epoch {
                            in_worklist_stamp[df] = epoch;
                            worklist.push_back(df);
                        }
                    }
                }
            }
        }
    }

    // 3. Initialize SSA blocks and value table.
    let mut vals: Vec<SsaValInfo> = Vec::new();
    let mut ssa_blocks: Vec<SsaBlock> = func
        .blocks
        .iter()
        .map(|bb| SsaBlock {
            id: bb.id,
            phis: Vec::new(),
            stmts: Vec::new(),
            terminator: SsaTerminator::Unreachable,
            is_loop_header: bb.is_loop_header,
            loop_latch_target: bb.loop_latch_target,
        })
        .collect();

    // Allocate phi destinations upfront so incoming edges can populate args during DFS.
    for b in 0..num_blocks {
        phi_locals_in_block[b].sort_unstable();
        for (phi_idx, &lid) in phi_locals_in_block[b].iter().enumerate() {
            let dest = vals.len();
            vals.push(SsaValInfo {
                orig_local: lid,
                ty: func.locals[lid].ty.clone(),
                def: SsaDef::Phi { block: b, phi_idx },
            });
            ssa_blocks[b].phis.push(SsaPhi {
                dest,
                orig_local: lid,
                args: Vec::new(),
                removed: false,
            });
        }
    }

    // 4. Rename via DFS over the dominator tree.
    let mut stacks: Vec<Vec<SsaVal>> = vec![Vec::new(); num_locals];
    let mut param_set = vec![false; num_locals];
    for &pid in &func.params {
        if pid < num_locals && promotable[pid] {
            param_set[pid] = true;
            let v = vals.len();
            vals.push(SsaValInfo {
                orig_local: pid,
                ty: func.locals[pid].ty.clone(),
                def: SsaDef::Param(pid),
            });
            stacks[pid].push(v);
        }
    }

    let mut undef_val: Vec<Option<SsaVal>> = vec![None; num_locals];

    fn get_or_undef(
        lid: LocalId,
        stacks: &[Vec<SsaVal>],
        undef_val: &mut [Option<SsaVal>],
        vals: &mut Vec<SsaValInfo>,
        locals: &[LocalDecl],
    ) -> SsaVal {
        if let Some(&v) = stacks[lid].last() {
            return v;
        }
        if let Some(u) = undef_val[lid] {
            return u;
        }
        let u = vals.len();
        vals.push(SsaValInfo {
            orig_local: lid,
            ty: locals[lid].ty.clone(),
            def: SsaDef::Undef,
        });
        undef_val[lid] = Some(u);
        u
    }

    fn rename_place(
        place: &Place,
        promotable: &[bool],
        stacks: &[Vec<SsaVal>],
        undef_val: &mut [Option<SsaVal>],
        vals: &mut Vec<SsaValInfo>,
        locals: &[LocalDecl],
    ) -> SsaPlace {
        match place {
            Place::Local(lid) => SsaPlace::Local(*lid),
            Place::Static(s) => SsaPlace::Static(s.clone()),
            Place::Deref(lid) => SsaPlace::Deref(*lid),
            Place::Field {
                base,
                struct_name,
                field,
                through_ptr,
            } => SsaPlace::Field {
                base: Box::new(rename_place(base, promotable, stacks, undef_val, vals, locals)),
                struct_name: struct_name.clone(),
                field: field.clone(),
                through_ptr: *through_ptr,
            },
            Place::Index {
                base,
                index,
                through_ptr,
                array_len,
            } => SsaPlace::Index {
                base: Box::new(rename_place(base, promotable, stacks, undef_val, vals, locals)),
                index: Box::new(rename_operand(index, promotable, stacks, undef_val, vals, locals)),
                through_ptr: *through_ptr,
                array_len: *array_len,
            },
        }
    }

    fn rename_operand(
        op: &Operand,
        promotable: &[bool],
        stacks: &[Vec<SsaVal>],
        undef_val: &mut [Option<SsaVal>],
        vals: &mut Vec<SsaValInfo>,
        locals: &[LocalDecl],
    ) -> SsaOperand {
        match op {
            Operand::ConstInt(v, ty) => SsaOperand::ConstInt(*v, ty.clone()),
            Operand::ConstFloat(f, ty) => SsaOperand::ConstFloat(*f, ty.clone()),
            Operand::ConstBool(b) => SsaOperand::ConstBool(*b),
            Operand::ConstStr(s) => SsaOperand::ConstStr(s.clone()),
            Operand::ConstCStr(s) => SsaOperand::ConstCStr(s.clone()),
            Operand::FnAddr(s) => SsaOperand::FnAddr(s.clone()),
            Operand::Unit => SsaOperand::Unit,
            Operand::Copy(Place::Local(lid)) if *lid < promotable.len() && promotable[*lid] => {
                SsaOperand::Val(get_or_undef(*lid, stacks, undef_val, vals, locals))
            }
            Operand::Move(lid) if *lid < promotable.len() && promotable[*lid] => {
                SsaOperand::Val(get_or_undef(*lid, stacks, undef_val, vals, locals))
            }
            Operand::Copy(p) => SsaOperand::Copy(rename_place(
                p, promotable, stacks, undef_val, vals, locals,
            )),
            Operand::Move(lid) => SsaOperand::Move(*lid),
        }
    }

    fn rename_simd(
        sop: &SimdOp,
        promotable: &[bool],
        stacks: &[Vec<SsaVal>],
        undef_val: &mut [Option<SsaVal>],
        vals: &mut Vec<SsaValInfo>,
        locals: &[LocalDecl],
    ) -> SsaSimdOp {
        let mut ro = |op: &Operand| rename_operand(op, promotable, stacks, undef_val, vals, locals);
        match sop {
            SimdOp::Splat { value, vec_ty } => SsaSimdOp::Splat {
                value: ro(value),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::FromArray { array, vec_ty } => SsaSimdOp::FromArray {
                array: ro(array),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::ToArray { vector, vec_ty } => SsaSimdOp::ToArray {
                vector: ro(vector),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Extract {
                vector,
                lane,
                vec_ty,
            } => SsaSimdOp::Extract {
                vector: ro(vector),
                lane: ro(lane),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Insert {
                vector,
                lane,
                value,
                vec_ty,
            } => SsaSimdOp::Insert {
                vector: ro(vector),
                lane: ro(lane),
                value: ro(value),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Fma { a, b, c, vec_ty } => SsaSimdOp::Fma {
                a: ro(a),
                b: ro(b),
                c: ro(c),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Cmp {
                op,
                lhs,
                rhs,
                vec_ty,
            } => SsaSimdOp::Cmp {
                op: *op,
                lhs: ro(lhs),
                rhs: ro(rhs),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Select {
                mask,
                on_true,
                on_false,
                vec_ty,
            } => SsaSimdOp::Select {
                mask: ro(mask),
                on_true: ro(on_true),
                on_false: ro(on_false),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::MaskAny { mask, lanes } => SsaSimdOp::MaskAny {
                mask: ro(mask),
                lanes: *lanes,
            },
            SimdOp::MaskAll { mask, lanes } => SsaSimdOp::MaskAll {
                mask: ro(mask),
                lanes: *lanes,
            },
            SimdOp::MaskBitmask { mask, lanes } => SsaSimdOp::MaskBitmask {
                mask: ro(mask),
                lanes: *lanes,
            },
            SimdOp::Reduce { op, vector, vec_ty } => SsaSimdOp::Reduce {
                op: *op,
                vector: ro(vector),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Shuffle {
                a,
                b,
                indices,
                vec_ty,
            } => SsaSimdOp::Shuffle {
                a: ro(a),
                b: ro(b),
                indices: indices.clone(),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Load {
                base_ptr,
                offset,
                arr_len,
                vec_ty,
            } => SsaSimdOp::Load {
                base_ptr: ro(base_ptr),
                offset: ro(offset),
                arr_len: *arr_len,
                vec_ty: vec_ty.clone(),
            },
            SimdOp::MaskedLoad {
                base_ptr,
                offset,
                mask,
                default,
                arr_len,
                vec_ty,
            } => SsaSimdOp::MaskedLoad {
                base_ptr: ro(base_ptr),
                offset: ro(offset),
                mask: ro(mask),
                default: ro(default),
                arr_len: *arr_len,
                vec_ty: vec_ty.clone(),
            },
            SimdOp::CpuFeature(f) => SsaSimdOp::CpuFeature(f.clone()),
        }
    }

    fn rename_rvalue(
        rval: &Rvalue,
        promotable: &[bool],
        stacks: &[Vec<SsaVal>],
        undef_val: &mut [Option<SsaVal>],
        vals: &mut Vec<SsaValInfo>,
        locals: &[LocalDecl],
    ) -> SsaRvalue {
        match rval {
            Rvalue::Use(op) => {
                SsaRvalue::Use(rename_operand(op, promotable, stacks, undef_val, vals, locals))
            }
            Rvalue::Unary(u, op) => SsaRvalue::Unary(
                *u,
                rename_operand(op, promotable, stacks, undef_val, vals, locals),
            ),
            Rvalue::Binary(b, l, r) => SsaRvalue::Binary(
                *b,
                rename_operand(l, promotable, stacks, undef_val, vals, locals),
                rename_operand(r, promotable, stacks, undef_val, vals, locals),
            ),
            Rvalue::Ref { mutable, place } => SsaRvalue::Ref {
                mutable: *mutable,
                place: rename_place(place, promotable, stacks, undef_val, vals, locals),
            },
            Rvalue::Cast(op, ty) => SsaRvalue::Cast(
                rename_operand(op, promotable, stacks, undef_val, vals, locals),
                ty.clone(),
            ),
            Rvalue::BoxNew { value, inner_ty } => SsaRvalue::BoxNew {
                value: rename_operand(value, promotable, stacks, undef_val, vals, locals),
                inner_ty: inner_ty.clone(),
            },
            Rvalue::StructInit { name, fields } => SsaRvalue::StructInit {
                name: name.clone(),
                fields: fields
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            rename_operand(v, promotable, stacks, undef_val, vals, locals),
                        )
                    })
                    .collect(),
            },
            Rvalue::ArrayInit { elems, elem_ty } => SsaRvalue::ArrayInit {
                elems: elems
                    .iter()
                    .map(|e| rename_operand(e, promotable, stacks, undef_val, vals, locals))
                    .collect(),
                elem_ty: elem_ty.clone(),
            },
            Rvalue::ArrayRepeat {
                value,
                len,
                elem_ty,
            } => SsaRvalue::ArrayRepeat {
                value: rename_operand(value, promotable, stacks, undef_val, vals, locals),
                len: *len,
                elem_ty: elem_ty.clone(),
            },
            Rvalue::SimdOp(sop) => SsaRvalue::SimdOp(Box::new(rename_simd(
                sop, promotable, stacks, undef_val, vals, locals,
            ))),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rename_block(
        b: BlockId,
        func: &MirFunction,
        dom: &DomTree,
        promotable: &[bool],
        stacks: &mut [Vec<SsaVal>],
        undef_val: &mut [Option<SsaVal>],
        vals: &mut Vec<SsaValInfo>,
        ssa_blocks: &mut [SsaBlock],
    ) {
        let mut pushed: Vec<LocalId> = Vec::new();

        // Push phi definitions.
        for phi in &ssa_blocks[b].phis {
            stacks[phi.orig_local].push(phi.dest);
            pushed.push(phi.orig_local);
        }

        // Rename statements in order.
        let mut new_stmts = Vec::with_capacity(func.blocks[b].stmts.len());
        for (stmt_idx, stmt) in func.blocks[b].stmts.iter().enumerate() {
            let ssa_stmt = match stmt {
                MirStmt::Assign(place, rval) => {
                    let ssa_rval =
                        rename_rvalue(rval, promotable, stacks, undef_val, vals, &func.locals);
                    match place {
                        Place::Local(lid) if *lid < promotable.len() && promotable[*lid] => {
                            let new_v = vals.len();
                            vals.push(SsaValInfo {
                                orig_local: *lid,
                                ty: func.locals[*lid].ty.clone(),
                                def: SsaDef::Stmt { block: b, stmt_idx },
                            });
                            stacks[*lid].push(new_v);
                            pushed.push(*lid);
                            SsaStmt::Assign(SsaAssignDest::Val(new_v), ssa_rval)
                        }
                        _ => {
                            let ssa_place = rename_place(
                                place,
                                promotable,
                                stacks,
                                undef_val,
                                vals,
                                &func.locals,
                            );
                            SsaStmt::Assign(SsaAssignDest::Place(ssa_place), ssa_rval)
                        }
                    }
                }
                MirStmt::Call { dest, callee, args } => {
                    let ssa_args: Vec<SsaOperand> = args
                        .iter()
                        .map(|a| {
                            rename_operand(a, promotable, stacks, undef_val, vals, &func.locals)
                        })
                        .collect();
                    let ssa_dest = match dest {
                        Some(lid) if *lid < promotable.len() && promotable[*lid] => {
                            let new_v = vals.len();
                            vals.push(SsaValInfo {
                                orig_local: *lid,
                                ty: func.locals[*lid].ty.clone(),
                                def: SsaDef::Stmt { block: b, stmt_idx },
                            });
                            stacks[*lid].push(new_v);
                            pushed.push(*lid);
                            SsaCallDest::Val(new_v)
                        }
                        Some(lid) => SsaCallDest::Local(*lid),
                        None => SsaCallDest::None,
                    };
                    SsaStmt::Call {
                        dest: ssa_dest,
                        callee: callee.clone(),
                        args: ssa_args,
                    }
                }
                MirStmt::CallIndirect { dest, callee, args } => {
                    let ssa_callee =
                        rename_operand(callee, promotable, stacks, undef_val, vals, &func.locals);
                    let ssa_args: Vec<SsaOperand> = args
                        .iter()
                        .map(|a| {
                            rename_operand(a, promotable, stacks, undef_val, vals, &func.locals)
                        })
                        .collect();
                    let ssa_dest = match dest {
                        Some(lid) if *lid < promotable.len() && promotable[*lid] => {
                            let new_v = vals.len();
                            vals.push(SsaValInfo {
                                orig_local: *lid,
                                ty: func.locals[*lid].ty.clone(),
                                def: SsaDef::Stmt { block: b, stmt_idx },
                            });
                            stacks[*lid].push(new_v);
                            pushed.push(*lid);
                            SsaCallDest::Val(new_v)
                        }
                        Some(lid) => SsaCallDest::Local(*lid),
                        None => SsaCallDest::None,
                    };
                    SsaStmt::CallIndirect {
                        dest: ssa_dest,
                        callee: ssa_callee,
                        args: ssa_args,
                    }
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    arr_len,
                    vec_ty,
                } => SsaStmt::SimdStore {
                    base_ptr: rename_operand(
                        base_ptr,
                        promotable,
                        stacks,
                        undef_val,
                        vals,
                        &func.locals,
                    ),
                    offset: rename_operand(
                        offset,
                        promotable,
                        stacks,
                        undef_val,
                        vals,
                        &func.locals,
                    ),
                    mask: mask.as_ref().map(|m| {
                        rename_operand(m, promotable, stacks, undef_val, vals, &func.locals)
                    }),
                    value: rename_operand(
                        value,
                        promotable,
                        stacks,
                        undef_val,
                        vals,
                        &func.locals,
                    ),
                    arr_len: *arr_len,
                    vec_ty: vec_ty.clone(),
                },
                MirStmt::BoundsCheck { index, len } => SsaStmt::BoundsCheck {
                    index: rename_operand(
                        index,
                        promotable,
                        stacks,
                        undef_val,
                        vals,
                        &func.locals,
                    ),
                    len: *len,
                },
                MirStmt::Drop { place, ty, shallow } => SsaStmt::Drop {
                    place: rename_place(place, promotable, stacks, undef_val, vals, &func.locals),
                    ty: ty.clone(),
                    shallow: *shallow,
                },
            };
            new_stmts.push(ssa_stmt);
        }
        ssa_blocks[b].stmts = new_stmts;

        // Rename terminator.
        ssa_blocks[b].terminator = match &func.blocks[b].terminator {
            Terminator::Goto(t) => SsaTerminator::Goto(*t),
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => SsaTerminator::Branch {
                cond: rename_operand(cond, promotable, stacks, undef_val, vals, &func.locals),
                then_bb: *then_bb,
                else_bb: *else_bb,
            },
            Terminator::Return(opt) => SsaTerminator::Return(
                opt.as_ref()
                    .map(|o| rename_operand(o, promotable, stacks, undef_val, vals, &func.locals)),
            ),
            Terminator::Unreachable => SsaTerminator::Unreachable,
            Terminator::Trap => SsaTerminator::Trap,
        };

        // Populate phi arguments in each unique successor.
        for &succ in &dom.succs[b] {
            for phi in &mut ssa_blocks[succ].phis {
                let v = get_or_undef(phi.orig_local, stacks, undef_val, vals, &func.locals);
                phi.args.push((b, SsaOperand::Val(v)));
            }
        }

        // Recurse on dominator tree children.
        for &child in &dom.dom_children[b] {
            rename_block(
                child, func, dom, promotable, stacks, undef_val, vals, ssa_blocks,
            );
        }

        // Restore stacks.
        for lid in pushed.into_iter().rev() {
            stacks[lid].pop();
        }
    }

    if num_blocks > 0 {
        rename_block(
            0,
            func,
            &dom,
            &promotable,
            &mut stacks,
            &mut undef_val,
            &mut vals,
            &mut ssa_blocks,
        );
    }

    (
        SsaFunction {
            vals,
            blocks: ssa_blocks,
            promotable,
        },
        dom,
    )
}

/// Converts an `SsaFunction` back into non-SSA `MirFunction` form.
///
/// Soundness guarantees:
/// - Distinct live SSA values are assigned distinct `LocalId`s (preventing lost-copy interference).
/// - Critical edges carrying phi copies are split into trampoline blocks.
/// - Parallel phi copies on each incoming edge are sequentialized with cycle-breaking temporaries
///   (handling swap cycles safely).
pub(crate) fn destroy_ssa(ssa: &SsaFunction, dom: &DomTree, func: &mut MirFunction) {
    // 1. Determine which SSA values are actually used (live) in reachable blocks.
    //    First compute live phis iteratively so dead phis don't generate useless copies.
    let num_vals = ssa.vals.len();
    let mut val_used = vec![false; num_vals];

    // Seed with all non-phi uses in reachable blocks.
    for &b in &dom.rpo {
        for stmt in &ssa.blocks[b].stmts {
            for_each_stmt_operand(stmt, &mut |op| {
                visit_operand_vals(op, &mut |v| val_used[v] = true);
            });
        }
        for_each_term_operand(&ssa.blocks[b].terminator, &mut |op| {
            visit_operand_vals(op, &mut |v| val_used[v] = true);
        });
    }

    // Propagate liveness backwards through phis.
    let mut changed = true;
    while changed {
        changed = false;
        for &b in &dom.rpo {
            for phi in &ssa.blocks[b].phis {
                if phi.removed || !val_used[phi.dest] {
                    continue;
                }
                for (pred, arg) in &phi.args {
                    if !dom.reachable[*pred] {
                        continue;
                    }
                    visit_operand_vals(arg, &mut |v| {
                        if !val_used[v] {
                            val_used[v] = true;
                            changed = true;
                        }
                    });
                }
            }
        }
    }

    // Also mark values defined by non-dead statements that stay in reachable blocks so every
    // emitted stmt has a valid LocalId target. Skip dead pure `Use` copies to avoid allocating
    // unused `_ssa_*` locals.
    let mut val_needs_local = val_used.clone();
    for &b in &dom.rpo {
        for stmt in &ssa.blocks[b].stmts {
            match stmt {
                SsaStmt::Assign(SsaAssignDest::Val(_v), SsaRvalue::Use(_)) => {
                    // Only needs a local if actually used.
                }
                SsaStmt::Assign(SsaAssignDest::Val(v), _)
                | SsaStmt::Call {
                    dest: SsaCallDest::Val(v),
                    ..
                }
                | SsaStmt::CallIndirect {
                    dest: SsaCallDest::Val(v),
                    ..
                } => {
                    val_needs_local[*v] = true;
                }
                _ => {}
            }
        }
    }

    // 2. Assign a unique LocalId to every SSA value that needs one.
    //    - Param(lid) MUST map to lid.
    //    - Other values reuse orig_local if unclaimed; otherwise allocate a fresh local.
    let mut val_to_local: Vec<Option<LocalId>> = vec![None; num_vals];
    let mut local_claimed = vec![false; func.locals.len()];

    for (v, info) in ssa.vals.iter().enumerate() {
        if let SsaDef::Param(lid) = info.def {
            val_to_local[v] = Some(lid);
            if lid < local_claimed.len() {
                local_claimed[lid] = true;
            }
        }
    }

    for (v, info) in ssa.vals.iter().enumerate() {
        if val_to_local[v].is_some() || !val_needs_local[v] {
            continue;
        }
        if matches!(info.def, SsaDef::Undef) {
            val_to_local[v] = Some(info.orig_local);
            continue;
        }
        if info.orig_local < local_claimed.len() && !local_claimed[info.orig_local] {
            local_claimed[info.orig_local] = true;
            val_to_local[v] = Some(info.orig_local);
        } else {
            let new_id = func.locals.len();
            let orig = &func.locals[info.orig_local];
            func.locals.push(LocalDecl {
                id: new_id,
                name: format!("_ssa_{}_{}", orig.name, v),
                ty: info.ty.clone(),
                alias: orig.alias,
            });
            val_to_local[v] = Some(new_id);
        }
    }

    // Helpers to lower SsaOperand/SsaPlace/SsaRvalue/SsaStmt/SsaTerminator back to MIR.
    let lower_place = |p: &SsaPlace, v2l: &[Option<LocalId>]| -> Place {
        fn rec_p(p: &SsaPlace, v2l: &[Option<LocalId>]) -> Place {
            match p {
                SsaPlace::Local(lid) => Place::Local(*lid),
                SsaPlace::Static(s) => Place::Static(s.clone()),
                SsaPlace::Deref(lid) => Place::Deref(*lid),
                SsaPlace::Field {
                    base,
                    struct_name,
                    field,
                    through_ptr,
                } => Place::Field {
                    base: Box::new(rec_p(base, v2l)),
                    struct_name: struct_name.clone(),
                    field: field.clone(),
                    through_ptr: *through_ptr,
                },
                SsaPlace::Index {
                    base,
                    index,
                    through_ptr,
                    array_len,
                } => Place::Index {
                    base: Box::new(rec_p(base, v2l)),
                    index: Box::new(rec_op(index, v2l)),
                    through_ptr: *through_ptr,
                    array_len: *array_len,
                },
            }
        }
        fn rec_op(op: &SsaOperand, v2l: &[Option<LocalId>]) -> Operand {
            match op {
                SsaOperand::Val(v) => Operand::Copy(Place::Local(v2l[*v].expect("SSA val mapped"))),
                SsaOperand::ConstInt(c, ty) => Operand::ConstInt(*c, ty.clone()),
                SsaOperand::ConstFloat(f, ty) => Operand::ConstFloat(*f, ty.clone()),
                SsaOperand::ConstBool(b) => Operand::ConstBool(*b),
                SsaOperand::ConstStr(s) => Operand::ConstStr(s.clone()),
                SsaOperand::ConstCStr(s) => Operand::ConstCStr(s.clone()),
                SsaOperand::FnAddr(s) => Operand::FnAddr(s.clone()),
                SsaOperand::Unit => Operand::Unit,
                SsaOperand::Copy(p) => Operand::Copy(rec_p(p, v2l)),
                SsaOperand::Move(lid) => Operand::Move(*lid),
            }
        }
        rec_p(p, v2l)
    };

    let lower_op = |op: &SsaOperand, v2l: &[Option<LocalId>]| -> Operand {
        match op {
            SsaOperand::Val(v) => Operand::Copy(Place::Local(v2l[*v].expect("SSA val mapped"))),
            SsaOperand::ConstInt(c, ty) => Operand::ConstInt(*c, ty.clone()),
            SsaOperand::ConstFloat(f, ty) => Operand::ConstFloat(*f, ty.clone()),
            SsaOperand::ConstBool(b) => Operand::ConstBool(*b),
            SsaOperand::ConstStr(s) => Operand::ConstStr(s.clone()),
            SsaOperand::ConstCStr(s) => Operand::ConstCStr(s.clone()),
            SsaOperand::FnAddr(s) => Operand::FnAddr(s.clone()),
            SsaOperand::Unit => Operand::Unit,
            SsaOperand::Copy(p) => Operand::Copy(lower_place(p, v2l)),
            SsaOperand::Move(lid) => Operand::Move(*lid),
        }
    };

    let lower_simd = |sop: &SsaSimdOp, v2l: &[Option<LocalId>]| -> SimdOp {
        let lo = |op: &SsaOperand| lower_op(op, v2l);
        match sop {
            SsaSimdOp::Splat { value, vec_ty } => SimdOp::Splat {
                value: lo(value),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::FromArray { array, vec_ty } => SimdOp::FromArray {
                array: lo(array),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::ToArray { vector, vec_ty } => SimdOp::ToArray {
                vector: lo(vector),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Extract {
                vector,
                lane,
                vec_ty,
            } => SimdOp::Extract {
                vector: lo(vector),
                lane: lo(lane),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Insert {
                vector,
                lane,
                value,
                vec_ty,
            } => SimdOp::Insert {
                vector: lo(vector),
                lane: lo(lane),
                value: lo(value),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Fma { a, b, c, vec_ty } => SimdOp::Fma {
                a: lo(a),
                b: lo(b),
                c: lo(c),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Cmp {
                op,
                lhs,
                rhs,
                vec_ty,
            } => SimdOp::Cmp {
                op: *op,
                lhs: lo(lhs),
                rhs: lo(rhs),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Select {
                mask,
                on_true,
                on_false,
                vec_ty,
            } => SimdOp::Select {
                mask: lo(mask),
                on_true: lo(on_true),
                on_false: lo(on_false),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::MaskAny { mask, lanes } => SimdOp::MaskAny {
                mask: lo(mask),
                lanes: *lanes,
            },
            SsaSimdOp::MaskAll { mask, lanes } => SimdOp::MaskAll {
                mask: lo(mask),
                lanes: *lanes,
            },
            SsaSimdOp::MaskBitmask { mask, lanes } => SimdOp::MaskBitmask {
                mask: lo(mask),
                lanes: *lanes,
            },
            SsaSimdOp::Reduce { op, vector, vec_ty } => SimdOp::Reduce {
                op: *op,
                vector: lo(vector),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Shuffle {
                a,
                b,
                indices,
                vec_ty,
            } => SimdOp::Shuffle {
                a: lo(a),
                b: lo(b),
                indices: indices.clone(),
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::Load {
                base_ptr,
                offset,
                arr_len,
                vec_ty,
            } => SimdOp::Load {
                base_ptr: lo(base_ptr),
                offset: lo(offset),
                arr_len: *arr_len,
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::MaskedLoad {
                base_ptr,
                offset,
                mask,
                default,
                arr_len,
                vec_ty,
            } => SimdOp::MaskedLoad {
                base_ptr: lo(base_ptr),
                offset: lo(offset),
                mask: lo(mask),
                default: lo(default),
                arr_len: *arr_len,
                vec_ty: vec_ty.clone(),
            },
            SsaSimdOp::CpuFeature(f) => SimdOp::CpuFeature(f.clone()),
        }
    };

    let lower_rval = |rval: &SsaRvalue, v2l: &[Option<LocalId>]| -> Rvalue {
        match rval {
            SsaRvalue::Use(op) => Rvalue::Use(lower_op(op, v2l)),
            SsaRvalue::Unary(u, op) => Rvalue::Unary(*u, lower_op(op, v2l)),
            SsaRvalue::Binary(b, l, r) => Rvalue::Binary(*b, lower_op(l, v2l), lower_op(r, v2l)),
            SsaRvalue::Ref { mutable, place } => Rvalue::Ref {
                mutable: *mutable,
                place: lower_place(place, v2l),
            },
            SsaRvalue::Cast(op, ty) => Rvalue::Cast(lower_op(op, v2l), ty.clone()),
            SsaRvalue::BoxNew { value, inner_ty } => Rvalue::BoxNew {
                value: lower_op(value, v2l),
                inner_ty: inner_ty.clone(),
            },
            SsaRvalue::StructInit { name, fields } => Rvalue::StructInit {
                name: name.clone(),
                fields: fields
                    .iter()
                    .map(|(k, v)| (k.clone(), lower_op(v, v2l)))
                    .collect(),
            },
            SsaRvalue::ArrayInit { elems, elem_ty } => Rvalue::ArrayInit {
                elems: elems.iter().map(|e| lower_op(e, v2l)).collect(),
                elem_ty: elem_ty.clone(),
            },
            SsaRvalue::ArrayRepeat {
                value,
                len,
                elem_ty,
            } => Rvalue::ArrayRepeat {
                value: lower_op(value, v2l),
                len: *len,
                elem_ty: elem_ty.clone(),
            },
            SsaRvalue::SimdOp(sop) => Rvalue::SimdOp(Box::new(lower_simd(sop, v2l))),
        }
    };

    // 3. Rewrite all blocks back to MIR statements and terminators.
    for (b, ssa_bb) in ssa.blocks.iter().enumerate() {
        if !dom.reachable[b] {
            func.blocks[b].stmts.clear();
            func.blocks[b].terminator = Terminator::Unreachable;
            func.blocks[b].is_loop_header = false;
            func.blocks[b].loop_latch_target = None;
            continue;
        }
        let mut mir_stmts = Vec::with_capacity(ssa_bb.stmts.len());
        for stmt in &ssa_bb.stmts {
            if let SsaStmt::Assign(SsaAssignDest::Val(v), SsaRvalue::Use(_)) = stmt {
                if !val_used[*v] {
                    continue;
                }
            }
            let mir_stmt = match stmt {
                SsaStmt::Assign(dest, rval) => {
                    let mir_place = match dest {
                        SsaAssignDest::Val(v) => {
                            Place::Local(val_to_local[*v].expect("SSA assign dest mapped"))
                        }
                        SsaAssignDest::Place(p) => lower_place(p, &val_to_local),
                    };
                    MirStmt::Assign(mir_place, lower_rval(rval, &val_to_local))
                }
                SsaStmt::Call { dest, callee, args } => MirStmt::Call {
                    dest: match dest {
                        SsaCallDest::None => None,
                        SsaCallDest::Val(v) => Some(val_to_local[*v].expect("SSA call dest mapped")),
                        SsaCallDest::Local(lid) => Some(*lid),
                    },
                    callee: callee.clone(),
                    args: args.iter().map(|a| lower_op(a, &val_to_local)).collect(),
                },
                SsaStmt::CallIndirect { dest, callee, args } => MirStmt::CallIndirect {
                    dest: match dest {
                        SsaCallDest::None => None,
                        SsaCallDest::Val(v) => Some(val_to_local[*v].expect("SSA call dest mapped")),
                        SsaCallDest::Local(lid) => Some(*lid),
                    },
                    callee: lower_op(callee, &val_to_local),
                    args: args.iter().map(|a| lower_op(a, &val_to_local)).collect(),
                },
                SsaStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    arr_len,
                    vec_ty,
                } => MirStmt::SimdStore {
                    base_ptr: lower_op(base_ptr, &val_to_local),
                    offset: lower_op(offset, &val_to_local),
                    mask: mask.as_ref().map(|m| lower_op(m, &val_to_local)),
                    value: lower_op(value, &val_to_local),
                    arr_len: *arr_len,
                    vec_ty: vec_ty.clone(),
                },
                SsaStmt::BoundsCheck { index, len } => MirStmt::BoundsCheck {
                    index: lower_op(index, &val_to_local),
                    len: *len,
                },
                SsaStmt::Drop { place, ty, shallow } => MirStmt::Drop {
                    place: lower_place(place, &val_to_local),
                    ty: ty.clone(),
                    shallow: *shallow,
                },
            };
            mir_stmts.push(mir_stmt);
        }
        func.blocks[b].stmts = mir_stmts;
        func.blocks[b].terminator = match &ssa_bb.terminator {
            SsaTerminator::Goto(t) => Terminator::Goto(*t),
            SsaTerminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => Terminator::Branch {
                cond: lower_op(cond, &val_to_local),
                then_bb: *then_bb,
                else_bb: *else_bb,
            },
            SsaTerminator::Return(opt) => {
                Terminator::Return(opt.as_ref().map(|o| lower_op(o, &val_to_local)))
            }
            SsaTerminator::Unreachable => Terminator::Unreachable,
            SsaTerminator::Trap => Terminator::Trap,
        };
        func.blocks[b].is_loop_header = ssa_bb.is_loop_header;
        func.blocks[b].loop_latch_target = ssa_bb.loop_latch_target;
    }

    // 4. Collect parallel copies per CFG edge (pred -> target) from live phis.
    let mut edge_copies: HashMap<(BlockId, BlockId), Vec<(LocalId, Operand)>> = HashMap::new();
    for &b in &dom.rpo {
        for phi in &ssa.blocks[b].phis {
            if phi.removed || !val_used[phi.dest] {
                continue;
            }
            let dst_lid = val_to_local[phi.dest].expect("live phi dest mapped");
            for (pred, arg) in &phi.args {
                if !dom.reachable[*pred] {
                    continue;
                }
                // Skip copies from Undef (matches original non-SSA MIR behavior).
                if let SsaOperand::Val(v) = arg {
                    if matches!(ssa.vals[*v].def, SsaDef::Undef) {
                        continue;
                    }
                }
                let src_op = lower_op(arg, &val_to_local);
                // Skip self-copies dst = dst.
                if matches!(src_op, Operand::Copy(Place::Local(src_lid)) if src_lid == dst_lid) {
                    continue;
                }
                edge_copies.entry((*pred, b)).or_default().push((dst_lid, src_op));
            }
        }
    }

    // 5. Emit sequentialized parallel copies in deterministic edge order.
    let mut edges: Vec<(BlockId, BlockId)> = edge_copies.keys().copied().collect();
    edges.sort_unstable();

    for (pred, target) in edges {
        let copies = edge_copies.remove(&(pred, target)).unwrap();
        if copies.is_empty() {
            continue;
        }
        let stmts = sequentialize_parallel_copies(copies, &mut func.locals);

        let is_critical = match func.blocks[pred].terminator {
            Terminator::Branch {
                then_bb, else_bb, ..
            } => then_bb != else_bb,
            _ => false,
        };

        if !is_critical {
            func.blocks[pred].stmts.extend(stmts);
        } else {
            // Split critical edge pred -> target with a trampoline block.
            let tramp_id = func.blocks.len();
            let latch = if func.blocks[pred].loop_latch_target == Some(target) {
                func.blocks[pred].loop_latch_target = None;
                Some(target)
            } else {
                None
            };
            func.blocks.push(BasicBlock {
                id: tramp_id,
                stmts,
                terminator: Terminator::Goto(target),
                is_loop_header: false,
                loop_latch_target: latch,
            });
            if let Terminator::Branch {
                then_bb, else_bb, ..
            } = &mut func.blocks[pred].terminator
            {
                if *then_bb == target {
                    *then_bb = tramp_id;
                }
                if *else_bb == target {
                    *else_bb = tramp_id;
                }
            }
        }
    }
}

/// Sequentializes a set of parallel assignments `(dst_i := src_i)` into an equivalent
/// sequence of `MirStmt::Assign` statements, allocating fresh temporary locals to break
/// any swap cycles (e.g., `a := b; b := a`).
pub(crate) fn sequentialize_parallel_copies(
    mut pending: Vec<(LocalId, Operand)>,
    locals: &mut Vec<LocalDecl>,
) -> Vec<MirStmt> {
    pending.retain(|(dst, src)| !matches!(src, Operand::Copy(Place::Local(s)) if *s == *dst));
    let mut result = Vec::with_capacity(pending.len() + 2);

    while !pending.is_empty() {
        // Find a copy whose destination is not read as a source by any other remaining copy.
        let ready_idx = pending.iter().position(|(dst, _)| {
            !pending.iter().any(|(_, src)| {
                matches!(src, Operand::Copy(Place::Local(s)) | Operand::Move(s) if *s == *dst)
            })
        });

        if let Some(idx) = ready_idx {
            let (dst, src) = pending.remove(idx);
            result.push(MirStmt::Assign(Place::Local(dst), Rvalue::Use(src)));
        } else {
            // All remaining copies are in cycle(s). Break a cycle by saving pending[0].0 to a fresh temp.
            let cycle_dst = pending[0].0;
            let tmp_id = locals.len();
            let dst_ty = locals[cycle_dst].ty.clone();
            locals.push(LocalDecl {
                id: tmp_id,
                name: format!("_ssa_swap_{}", tmp_id),
                ty: dst_ty,
                alias: AliasMeta::default(),
            });
            result.push(MirStmt::Assign(
                Place::Local(tmp_id),
                Rvalue::Use(Operand::Copy(Place::Local(cycle_dst))),
            ));
            for (_, src) in &mut pending {
                if matches!(src, Operand::Copy(Place::Local(s)) | Operand::Move(s) if *s == cycle_dst)
                {
                    *src = Operand::Copy(Place::Local(tmp_id));
                }
            }
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_local(id: LocalId, name: &str, ty: Type) -> LocalDecl {
        LocalDecl {
            id,
            name: name.to_string(),
            ty,
            alias: AliasMeta::default(),
        }
    }

    #[test]
    fn parallel_copy_swap_cycle_uses_temp() {
        let mut locals = vec![mk_local(0, "a", Type::I64), mk_local(1, "b", Type::I64)];
        let copies = vec![
            (0, Operand::Copy(Place::Local(1))),
            (1, Operand::Copy(Place::Local(0))),
        ];
        let stmts = sequentialize_parallel_copies(copies, &mut locals);
        assert_eq!(locals.len(), 3, "swap cycle must allocate 1 temporary local");
        assert_eq!(stmts.len(), 3, "swap cycle must emit tmp=a; a=b; b=tmp");
        assert!(matches!(
            stmts[0],
            MirStmt::Assign(Place::Local(2), Rvalue::Use(Operand::Copy(Place::Local(0))))
        ));
        assert!(matches!(
            stmts[1],
            MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Copy(Place::Local(1))))
        ));
        assert!(matches!(
            stmts[2],
            MirStmt::Assign(Place::Local(1), Rvalue::Use(Operand::Copy(Place::Local(2))))
        ));
    }

    #[test]
    fn parallel_copy_chain_orders_without_temp() {
        // Parallel: a := b; b := c  -> sequential must emit a = b BEFORE b = c.
        let mut locals = vec![
            mk_local(0, "a", Type::I64),
            mk_local(1, "b", Type::I64),
            mk_local(2, "c", Type::I64),
        ];
        let copies = vec![
            (1, Operand::Copy(Place::Local(2))),
            (0, Operand::Copy(Place::Local(1))),
        ];
        let stmts = sequentialize_parallel_copies(copies, &mut locals);
        assert_eq!(locals.len(), 3, "acyclic chain should not allocate temporaries");
        assert_eq!(stmts.len(), 2);
        assert!(matches!(
            stmts[0],
            MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Copy(Place::Local(1))))
        ));
        assert!(matches!(
            stmts[1],
            MirStmt::Assign(Place::Local(1), Rvalue::Use(Operand::Copy(Place::Local(2))))
        ));
    }

    #[test]
    fn pruned_ssa_skips_phis_for_block_local_and_dead_locals() {
        // Diamond CFG:
        // bb0: branch cond -> bb1, bb2
        // bb1: live_var = 1; local_tmp = 10; _ = local_tmp + 1; dead_var = 99; goto bb3
        // bb2: live_var = 2; local_tmp = 20; _ = local_tmp + 2; goto bb3
        // bb3: return live_var
        // Only `live_var` (local 1) is live-in at bb3; `local_tmp` (local 2) and `dead_var` (local 3)
        // must NOT receive phi nodes at bb3.
        let func = MirFunction {
            name: "pruned_diamond".to_string(),
            params: vec![0],
            return_type: Type::I64,
            multiversion: None,
            fast_math: false,
            locals: vec![
                mk_local(0, "cond", Type::Bool),
                mk_local(1, "live_var", Type::I64),
                mk_local(2, "local_tmp", Type::I64),
                mk_local(3, "dead_var", Type::I64),
                mk_local(4, "sink", Type::I64),
            ],
            blocks: vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(0)),
                        then_bb: 1,
                        else_bb: 2,
                    },
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Use(Operand::ConstInt(1, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Use(Operand::ConstInt(10, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(2)),
                                Operand::ConstInt(1, Type::I64),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Use(Operand::ConstInt(99, Type::I64)),
                        ),
                    ],
                    terminator: Terminator::Goto(3),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Use(Operand::ConstInt(2, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Use(Operand::ConstInt(20, Type::I64)),
                        ),
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(2)),
                                Operand::ConstInt(2, Type::I64),
                            ),
                        ),
                    ],
                    terminator: Terminator::Goto(3),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 3,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        };

        let addr_taken = vec![false; func.locals.len()];
        let (ssa, _dom) = construct_ssa(&func, &addr_taken);
        let phi_locals: Vec<LocalId> = ssa.blocks[3].phis.iter().map(|p| p.orig_local).collect();
        assert_eq!(
            phi_locals,
            vec![1],
            "pruned SSA must place a phi only for live_var (local 1), not block-local or dead locals"
        );
    }
}
