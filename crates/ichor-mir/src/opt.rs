use std::collections::{HashMap, HashSet, VecDeque};

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_typeck::Type;

use crate::{BasicBlock, BlockId, LocalDecl, LocalId, MirFunction, MirProgram, MirStmt, Operand, Place, Rvalue, SimdOp, Terminator};

/// Configuration for MIR-level optimization passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MirOptConfig {
    pub opt_level: u8,
    pub overflow_checks: bool,
}

impl Default for MirOptConfig {
    fn default() -> Self {
        Self {
            opt_level: 2,
            overflow_checks: false,
        }
    }
}

/// Performs MIR-level optimizations: constant folding, algebraic simplification,
/// intra-block constant/copy propagation, temporary coalescing, dead-store elimination,
/// range-check elimination, CFG jump threading, and bounded small-function inlining.
pub fn optimize_mir(mir: &mut MirProgram) {
    optimize_mir_with_config(
        mir,
        MirOptConfig {
            opt_level: 2,
            overflow_checks: false,
        },
    );
}

pub fn optimize_mir_with_options(mir: &mut MirProgram, overflow_checks: bool) {
    optimize_mir_with_config(
        mir,
        MirOptConfig {
            opt_level: 2,
            overflow_checks,
        },
    );
}

/// Prunes functions unreachable from `main` when `mir` represents an executable program
/// (i.e. contains a `main` function). Preserves original relative function order and leaves
/// library/module-only MIR programs without `main` untouched.
pub fn prune_unreachable_functions(mir: &mut MirProgram) {
    let Some(main_idx) = mir.functions.iter().position(|f| f.name == "main") else {
        return;
    };
    if mir.functions.len() <= 1 {
        return;
    }

    let name_to_idx: HashMap<&str, usize> = mir
        .functions
        .iter()
        .enumerate()
        .map(|(idx, f)| (f.name.as_str(), idx))
        .collect();

    let mut visited = vec![false; mir.functions.len()];
    let mut worklist = VecDeque::new();
    visited[main_idx] = true;
    worklist.push_back(main_idx);

    fn mark_name(
        name: &str,
        name_to_idx: &HashMap<&str, usize>,
        visited: &mut [bool],
        worklist: &mut VecDeque<usize>,
    ) {
        if let Some(&idx) = name_to_idx.get(name) {
            if !visited[idx] {
                visited[idx] = true;
                worklist.push_back(idx);
            }
        }
    }

    fn visit_operand(
        op: &Operand,
        name_to_idx: &HashMap<&str, usize>,
        visited: &mut [bool],
        worklist: &mut VecDeque<usize>,
    ) {
        match op {
            Operand::FnAddr(name) => mark_name(name, name_to_idx, visited, worklist),
            Operand::Copy(place) => visit_place(place, name_to_idx, visited, worklist),
            _ => {}
        }
    }

    fn visit_place(
        place: &Place,
        name_to_idx: &HashMap<&str, usize>,
        visited: &mut [bool],
        worklist: &mut VecDeque<usize>,
    ) {
        match place {
            Place::Field { base, .. } => visit_place(base, name_to_idx, visited, worklist),
            Place::Index { base, index, .. } => {
                visit_place(base, name_to_idx, visited, worklist);
                visit_operand(index, name_to_idx, visited, worklist);
            }
            Place::Local(_) | Place::Static(_) | Place::Deref(_) => {}
        }
    }

    fn visit_rvalue(
        rval: &Rvalue,
        name_to_idx: &HashMap<&str, usize>,
        visited: &mut [bool],
        worklist: &mut VecDeque<usize>,
    ) {
        match rval {
            Rvalue::Use(op) | Rvalue::Unary(_, op) | Rvalue::Cast(op, _) => {
                visit_operand(op, name_to_idx, visited, worklist);
            }
            Rvalue::Binary(_, l, r) => {
                visit_operand(l, name_to_idx, visited, worklist);
                visit_operand(r, name_to_idx, visited, worklist);
            }
            Rvalue::Ref { place, .. } => visit_place(place, name_to_idx, visited, worklist),
            Rvalue::BoxNew { value, .. } | Rvalue::ArrayRepeat { value, .. } => {
                visit_operand(value, name_to_idx, visited, worklist);
            }
            Rvalue::StructInit { fields, .. } => {
                for (_, op) in fields {
                    visit_operand(op, name_to_idx, visited, worklist);
                }
            }
            Rvalue::ArrayInit { elems, .. } => {
                for op in elems {
                    visit_operand(op, name_to_idx, visited, worklist);
                }
            }
            Rvalue::SimdOp(_) => {}
        }
    }

    while let Some(idx) = worklist.pop_front() {
        let func = &mir.functions[idx];
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    MirStmt::Assign(place, rval) => {
                        visit_place(place, &name_to_idx, &mut visited, &mut worklist);
                        visit_rvalue(rval, &name_to_idx, &mut visited, &mut worklist);
                    }
                    MirStmt::Call { callee, args, .. } => {
                        if let Some(target_fn) = callee.strip_prefix("__ichor_fn_addr_") {
                            mark_name(target_fn, &name_to_idx, &mut visited, &mut worklist);
                        } else if let Some(wname) = callee
                            .strip_prefix("sync_scope_spawn_async::")
                            .or_else(|| callee.strip_prefix("sync_detached_spawn_async::"))
                        {
                            let poll_name = format!("__poll_{}", wname);
                            mark_name(&poll_name, &name_to_idx, &mut visited, &mut worklist);
                        } else if let Some(wname) = callee
                            .strip_prefix("sync_scope_spawn_typed::")
                            .or_else(|| callee.strip_prefix("sync_detached_spawn_typed::"))
                        {
                            mark_name(wname, &name_to_idx, &mut visited, &mut worklist);
                        } else {
                            mark_name(callee, &name_to_idx, &mut visited, &mut worklist);
                        }
                        for arg in args {
                            visit_operand(arg, &name_to_idx, &mut visited, &mut worklist);
                        }
                    }
                    MirStmt::CallIndirect { callee, args, .. } => {
                        visit_operand(callee, &name_to_idx, &mut visited, &mut worklist);
                        for arg in args {
                            visit_operand(arg, &name_to_idx, &mut visited, &mut worklist);
                        }
                    }
                    MirStmt::SimdStore {
                        base_ptr,
                        offset,
                        mask,
                        value,
                        ..
                    } => {
                        visit_operand(base_ptr, &name_to_idx, &mut visited, &mut worklist);
                        visit_operand(offset, &name_to_idx, &mut visited, &mut worklist);
                        if let Some(m) = mask {
                            visit_operand(m, &name_to_idx, &mut visited, &mut worklist);
                        }
                        visit_operand(value, &name_to_idx, &mut visited, &mut worklist);
                    }
                    MirStmt::BoundsCheck { index, .. } => {
                        visit_operand(index, &name_to_idx, &mut visited, &mut worklist);
                    }
                    MirStmt::Drop { place, .. } => {
                        visit_place(place, &name_to_idx, &mut visited, &mut worklist);
                    }
                }
            }
            match &bb.terminator {
                Terminator::Branch { cond, .. } => {
                    visit_operand(cond, &name_to_idx, &mut visited, &mut worklist);
                }
                Terminator::Return(Some(op)) => {
                    visit_operand(op, &name_to_idx, &mut visited, &mut worklist);
                }
                _ => {}
            }
        }
    }

    if visited.iter().all(|&v| v) {
        return;
    }

    let mut idx = 0usize;
    mir.functions.retain(|_| {
        let keep = visited[idx];
        idx += 1;
        keep
    });
}

fn optimize_functions_parallel(funcs: &mut [MirFunction], overflow_checks: bool) {
    const PARALLEL_MIN_FUNCS: usize = 16;
    if funcs.len() < PARALLEL_MIN_FUNCS {
        for func in funcs {
            optimize_function(func, overflow_checks);
        }
        return;
    }
    let num_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(funcs.len());
    if num_threads <= 1 {
        for func in funcs {
            optimize_function(func, overflow_checks);
        }
        return;
    }
    let chunk_size = funcs.len().div_ceil(num_threads);
    std::thread::scope(|s| {
        for chunk in funcs.chunks_mut(chunk_size) {
            s.spawn(move || {
                for func in chunk {
                    optimize_function(func, overflow_checks);
                }
            });
        }
    });
}

fn optimize_dirty_functions_parallel(
    funcs: &mut [MirFunction],
    dirty_funcs: &[usize],
    overflow_checks: bool,
) {
    const PARALLEL_MIN_DIRTY: usize = 16;
    if dirty_funcs.len() < PARALLEL_MIN_DIRTY {
        for &func_idx in dirty_funcs {
            optimize_function(&mut funcs[func_idx], overflow_checks);
        }
        return;
    }
    let num_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(dirty_funcs.len());
    if num_threads <= 1 {
        for &func_idx in dirty_funcs {
            optimize_function(&mut funcs[func_idx], overflow_checks);
        }
        return;
    }
    let mut is_dirty = vec![false; funcs.len()];
    for &idx in dirty_funcs {
        if idx < is_dirty.len() {
            is_dirty[idx] = true;
        }
    }
    let chunk_size = funcs.len().div_ceil(num_threads);
    let dirty_ref = &is_dirty;
    std::thread::scope(|s| {
        for (chunk_idx, chunk) in funcs.chunks_mut(chunk_size).enumerate() {
            let base = chunk_idx * chunk_size;
            s.spawn(move || {
                for (offset, func) in chunk.iter_mut().enumerate() {
                    if dirty_ref[base + offset] {
                        optimize_function(func, overflow_checks);
                    }
                }
            });
        }
    });
}

/// Performs MIR-level optimizations controlled by `MirOptConfig`:
/// - `opt_level == 0`: skips all MIR optimization passes.
/// - `opt_level == 1`: runs per-function passes and limits inlining to 1 round of tiny single-block callees.
/// - `opt_level >= 2`: runs full per-function passes and up to 3 rounds of bounded inlining.
pub fn optimize_mir_with_config(mir: &mut MirProgram, config: MirOptConfig) {
    if config.opt_level == 0 {
        return;
    }

    optimize_functions_parallel(&mut mir.functions, config.overflow_checks);

    let (inline_rounds, max_inline_blocks, max_inline_stmts) = if config.opt_level == 1 {
        (1usize, 1usize, 8usize)
    } else {
        (3usize, 8usize, 20usize)
    };

    // Run bounded inlining rounds (level 1: single-block tiny helpers; level 2+: helper chains like a -> b -> c)
    for _ in 0..inline_rounds {
        let dirty_funcs = inline_small_functions(mir, max_inline_blocks, max_inline_stmts);
        if dirty_funcs.is_empty() {
            break;
        }
        optimize_dirty_functions_parallel(&mut mir.functions, &dirty_funcs, config.overflow_checks);
    }
}

fn optimize_function(func: &mut MirFunction, overflow_checks: bool) {
    for _pass in 0..4 {
        let mut changed = false;

        // 1. Constant folding & algebraic simplification
        for bb in &mut func.blocks {
            for stmt in &mut bb.stmts {
                if let MirStmt::Assign(_, rval) = stmt {
                    if fold_and_simplify_rvalue(rval, &func.locals, overflow_checks) {
                        changed = true;
                    }
                }
            }
        }

        // 2. Dominator-based internal SSA + SCCP + Scoped GVN
        let mut addr_taken = compute_addr_taken(func);
        if run_ssa_sccp_gvn(func, &addr_taken, overflow_checks) {
            changed = true;
            // Recompute addr_taken only when SSA destruction actually mutated `func`.
            addr_taken = compute_addr_taken(func);
        }

        // 3. Intra-block constant & copy propagation
        if propagate_copies_and_consts(func, &addr_taken) {
            changed = true;
        }

        // 4. Re-fold after propagation
        for bb in &mut func.blocks {
            for stmt in &mut bb.stmts {
                if let MirStmt::Assign(_, rval) = stmt {
                    if fold_and_simplify_rvalue(rval, &func.locals, overflow_checks) {
                        changed = true;
                    }
                }
            }
        }

        // 5. Adjacent temporary coalescing: `_t = rval; x = _t;` -> `x = rval;`
        if coalesce_temps(func, &addr_taken) {
            changed = true;
        }

        // 6. Range-check elimination (constant in-bounds + provably bounded loop induction vars)
        if eliminate_bounds_checks(func, &addr_taken) {
            changed = true;
        }

        // 7. Dead store elimination
        if eliminate_dead_stores(func, &addr_taken, overflow_checks) {
            changed = true;
        }

        // 8. CFG simplification (constant branches + jump threading)
        if simplify_cfg(func) {
            changed = true;
        }

        if !changed {
            break;
        }
    }

    compact_dead_locals(func);
}

fn run_ssa_sccp_gvn(func: &mut MirFunction, addr_taken: &[bool], overflow_checks: bool) -> bool {
    if func.blocks.is_empty() {
        return false;
    }
    let (mut ssa, mut dom) = crate::ssa::construct_ssa(func, addr_taken);
    let sccp = crate::sccp::run_sccp(&mut ssa, &func.locals, overflow_checks);
    if sccp.cfg_changed {
        dom = ssa.compute_dom_tree();
    }
    let gvn_changed = crate::gvn::run_gvn(&mut ssa, &dom, &func.locals, overflow_checks);
    if sccp.changed || gvn_changed {
        crate::ssa::destroy_ssa(&ssa, &dom, func);
        true
    } else {
        false
    }
}

fn visit_place_locals_mut(place: &mut Place, f: &mut impl FnMut(&mut LocalId)) {
    match place {
        Place::Local(lid) | Place::Deref(lid) => f(lid),
        Place::Static(_) => {}
        Place::Field { base, .. } => visit_place_locals_mut(base, f),
        Place::Index { base, index, .. } => {
            visit_place_locals_mut(base, f);
            visit_operand_locals_mut(index, f);
        }
    }
}

fn visit_operand_locals_mut(op: &mut Operand, f: &mut impl FnMut(&mut LocalId)) {
    match op {
        Operand::Copy(place) => visit_place_locals_mut(place, f),
        Operand::Move(lid) => f(lid),
        Operand::ConstInt(_, _)
        | Operand::ConstFloat(_, _)
        | Operand::ConstBool(_)
        | Operand::ConstStr(_)
        | Operand::ConstCStr(_)
        | Operand::FnAddr(_)
        | Operand::Unit => {}
    }
}

fn visit_simd_locals_mut(sop: &mut SimdOp, f: &mut impl FnMut(&mut LocalId)) {
    match sop {
        SimdOp::Splat { value, .. } => visit_operand_locals_mut(value, f),
        SimdOp::FromArray { array, .. } => visit_operand_locals_mut(array, f),
        SimdOp::ToArray { vector, .. } => visit_operand_locals_mut(vector, f),
        SimdOp::Extract { vector, lane, .. } => {
            visit_operand_locals_mut(vector, f);
            visit_operand_locals_mut(lane, f);
        }
        SimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            visit_operand_locals_mut(vector, f);
            visit_operand_locals_mut(lane, f);
            visit_operand_locals_mut(value, f);
        }
        SimdOp::Fma { a, b, c, .. } => {
            visit_operand_locals_mut(a, f);
            visit_operand_locals_mut(b, f);
            visit_operand_locals_mut(c, f);
        }
        SimdOp::Cmp { lhs, rhs, .. } => {
            visit_operand_locals_mut(lhs, f);
            visit_operand_locals_mut(rhs, f);
        }
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            visit_operand_locals_mut(mask, f);
            visit_operand_locals_mut(on_true, f);
            visit_operand_locals_mut(on_false, f);
        }
        SimdOp::MaskAny { mask, .. }
        | SimdOp::MaskAll { mask, .. }
        | SimdOp::MaskBitmask { mask, .. } => visit_operand_locals_mut(mask, f),
        SimdOp::Reduce { vector, .. } => visit_operand_locals_mut(vector, f),
        SimdOp::Shuffle { a, b, .. } => {
            visit_operand_locals_mut(a, f);
            visit_operand_locals_mut(b, f);
        }
        SimdOp::Load {
            base_ptr, offset, ..
        } => {
            visit_operand_locals_mut(base_ptr, f);
            visit_operand_locals_mut(offset, f);
        }
        SimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            visit_operand_locals_mut(base_ptr, f);
            visit_operand_locals_mut(offset, f);
            visit_operand_locals_mut(mask, f);
            visit_operand_locals_mut(default, f);
        }
        SimdOp::CpuFeature(_) => {}
    }
}

fn visit_rvalue_locals_mut(rval: &mut Rvalue, f: &mut impl FnMut(&mut LocalId)) {
    match rval {
        Rvalue::Use(op)
        | Rvalue::Unary(_, op)
        | Rvalue::Cast(op, _)
        | Rvalue::BoxNew { value: op, .. }
        | Rvalue::ArrayRepeat { value: op, .. } => visit_operand_locals_mut(op, f),
        Rvalue::Binary(_, l, r) => {
            visit_operand_locals_mut(l, f);
            visit_operand_locals_mut(r, f);
        }
        Rvalue::Ref { place, .. } => visit_place_locals_mut(place, f),
        Rvalue::StructInit { fields, .. } => {
            for (_, op) in fields {
                visit_operand_locals_mut(op, f);
            }
        }
        Rvalue::ArrayInit { elems, .. } => {
            for op in elems {
                visit_operand_locals_mut(op, f);
            }
        }
        Rvalue::SimdOp(sop) => visit_simd_locals_mut(sop, f),
    }
}

fn visit_function_body_locals_mut(func: &mut MirFunction, f: &mut impl FnMut(&mut LocalId)) {
    for bb in &mut func.blocks {
        for stmt in &mut bb.stmts {
            match stmt {
                MirStmt::Assign(place, rval) => {
                    visit_place_locals_mut(place, f);
                    visit_rvalue_locals_mut(rval, f);
                }
                MirStmt::Call { dest, args, .. } => {
                    if let Some(lid) = dest {
                        f(lid);
                    }
                    for arg in args {
                        visit_operand_locals_mut(arg, f);
                    }
                }
                MirStmt::CallIndirect { dest, callee, args } => {
                    if let Some(lid) = dest {
                        f(lid);
                    }
                    visit_operand_locals_mut(callee, f);
                    for arg in args {
                        visit_operand_locals_mut(arg, f);
                    }
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    ..
                } => {
                    visit_operand_locals_mut(base_ptr, f);
                    visit_operand_locals_mut(offset, f);
                    if let Some(m) = mask {
                        visit_operand_locals_mut(m, f);
                    }
                    visit_operand_locals_mut(value, f);
                }
                MirStmt::BoundsCheck { index, .. } => visit_operand_locals_mut(index, f),
                MirStmt::Drop { place, .. } => visit_place_locals_mut(place, f),
            }
        }
        match &mut bb.terminator {
            Terminator::Branch { cond, .. } => visit_operand_locals_mut(cond, f),
            Terminator::Return(Some(op)) => visit_operand_locals_mut(op, f),
            Terminator::Goto(_)
            | Terminator::Return(None)
            | Terminator::Unreachable
            | Terminator::Trap => {}
        }
    }
}

/// Removes all unreferenced non-parameter locals from `func.locals`, preserving
/// `func.params` and remapping all remaining `LocalId` references densely.
pub(crate) fn compact_dead_locals(func: &mut MirFunction) {
    let num_locals = func.locals.len();
    if num_locals == 0 {
        return;
    }

    let mut keep = vec![false; num_locals];
    for &pid in &func.params {
        if pid < num_locals {
            keep[pid] = true;
        }
    }
    if keep.iter().all(|&k| k) {
        return;
    }

    visit_function_body_locals_mut(func, &mut |lid| {
        if *lid < num_locals {
            keep[*lid] = true;
        }
    });

    if keep.iter().all(|&k| k) {
        return;
    }

    let mut remap = vec![0usize; num_locals];
    let mut new_locals = Vec::with_capacity(keep.iter().filter(|&&k| k).count());
    let old_locals = std::mem::take(&mut func.locals);
    for (old_id, mut decl) in old_locals.into_iter().enumerate() {
        if keep[old_id] {
            let new_id = new_locals.len();
            remap[old_id] = new_id;
            decl.id = new_id;
            new_locals.push(decl);
        }
    }
    func.locals = new_locals;

    for pid in &mut func.params {
        if *pid < num_locals {
            *pid = remap[*pid];
        }
    }
    visit_function_body_locals_mut(func, &mut |lid| {
        if *lid < num_locals {
            *lid = remap[*lid];
        }
    });
}

fn place_root_local(place: &Place) -> LocalId {
    match place {
        Place::Local(lid) | Place::Deref(lid) => *lid,
        Place::Static(_) => usize::MAX,
        Place::Field { base, .. } | Place::Index { base, .. } => place_root_local(base),
    }
}

fn compute_addr_taken(func: &MirFunction) -> Vec<bool> {
    let mut taken = vec![false; func.locals.len()];
    for bb in &func.blocks {
        for stmt in &bb.stmts {
            if let MirStmt::Assign(_, Rvalue::Ref { place, .. }) = stmt {
                let root = place_root_local(place);
                if root < taken.len() {
                    taken[root] = true;
                }
            }
        }
    }
    taken
}

fn operand_type(op: &Operand, locals: &[LocalDecl]) -> Option<Type> {
    match op {
        Operand::ConstInt(_, ty) => Some(ty.clone()),
        Operand::ConstFloat(_, ty) => Some(ty.clone()),
        Operand::ConstBool(_) => Some(Type::Bool),
        Operand::ConstStr(_) => Some(Type::RawPtr {
            mutable: false,
            inner: Box::new(Type::U8),
        }),
        Operand::Unit => Some(Type::Unit),
        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
            locals.get(*lid).map(|d| d.ty.clone())
        }
        _ => None,
    }
}

fn int_bit_width(ty: &Type) -> Option<u32> {
    match ty {
        Type::I8 | Type::U8 => Some(8),
        Type::I16 | Type::U16 => Some(16),
        Type::I32 | Type::U32 => Some(32),
        Type::I64 | Type::U64 => Some(64),
        _ => None,
    }
}

pub(crate) fn normalize_int(v: i64, ty: &Type) -> i64 {
    match ty {
        Type::I8 => (v as i8) as i64,
        Type::U8 => (v as u8) as i64,
        Type::I16 => (v as i16) as i64,
        Type::U16 => (v as u16) as i64,
        Type::I32 => (v as i32) as i64,
        Type::U32 | Type::Char => (v as u32) as i64,
        Type::I64 | Type::U64 => v,
        _ => v,
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ConstVal {
    Int(i64, Type),
    Float(f64, Type),
    Bool(bool),
    Unit,
}

impl ConstVal {
    pub(crate) fn int(v: i64, ty: Type) -> Self {
        let nv = normalize_int(v, &ty);
        ConstVal::Int(nv, ty)
    }

    pub(crate) fn float(f: f64, ty: Type) -> Self {
        let nf = if ty == Type::F32 { (f as f32) as f64 } else { f };
        ConstVal::Float(nf, ty)
    }

    pub(crate) fn same_const(&self, other: &Self) -> bool {
        match (self, other) {
            (ConstVal::Int(a, ta), ConstVal::Int(b, tb)) => a == b && ta == tb,
            (ConstVal::Float(a, ta), ConstVal::Float(b, tb)) => {
                a.to_bits() == b.to_bits() && ta == tb
            }
            (ConstVal::Bool(a), ConstVal::Bool(b)) => a == b,
            (ConstVal::Unit, ConstVal::Unit) => true,
            _ => false,
        }
    }

    pub(crate) fn to_mir_operand(&self) -> Operand {
        match self {
            ConstVal::Int(v, ty) => Operand::ConstInt(*v, ty.clone()),
            ConstVal::Float(f, ty) => Operand::ConstFloat(*f, ty.clone()),
            ConstVal::Bool(b) => Operand::ConstBool(*b),
            ConstVal::Unit => Operand::Unit,
        }
    }

    pub(crate) fn to_ssa_operand(&self) -> crate::ssa::SsaOperand {
        match self {
            ConstVal::Int(v, ty) => crate::ssa::SsaOperand::ConstInt(*v, ty.clone()),
            ConstVal::Float(f, ty) => crate::ssa::SsaOperand::ConstFloat(*f, ty.clone()),
            ConstVal::Bool(b) => crate::ssa::SsaOperand::ConstBool(*b),
            ConstVal::Unit => crate::ssa::SsaOperand::Unit,
        }
    }
}

pub(crate) fn fold_float_binop(op: BinaryOp, a: f64, b: f64, ty: &Type) -> Option<ConstVal> {
    if *ty == Type::F32 {
        let fa = a as f32;
        let fb = b as f32;
        match op {
            BinaryOp::Add => {
                let r = fa + fb;
                r.is_finite().then_some(ConstVal::Float(r as f64, Type::F32))
            }
            BinaryOp::Sub => {
                let r = fa - fb;
                r.is_finite().then_some(ConstVal::Float(r as f64, Type::F32))
            }
            BinaryOp::Mul => {
                let r = fa * fb;
                r.is_finite().then_some(ConstVal::Float(r as f64, Type::F32))
            }
            BinaryOp::Div => {
                let r = fa / fb;
                r.is_finite().then_some(ConstVal::Float(r as f64, Type::F32))
            }
            BinaryOp::Rem => {
                let r = fa % fb;
                r.is_finite().then_some(ConstVal::Float(r as f64, Type::F32))
            }
            BinaryOp::Eq => Some(ConstVal::Bool(fa == fb)),
            BinaryOp::Ne => Some(ConstVal::Bool(fa != fb)),
            BinaryOp::Lt => Some(ConstVal::Bool(fa < fb)),
            BinaryOp::Le => Some(ConstVal::Bool(fa <= fb)),
            BinaryOp::Gt => Some(ConstVal::Bool(fa > fb)),
            BinaryOp::Ge => Some(ConstVal::Bool(fa >= fb)),
            _ => None,
        }
    } else {
        match op {
            BinaryOp::Add => {
                let r = a + b;
                r.is_finite().then(|| ConstVal::Float(r, ty.clone()))
            }
            BinaryOp::Sub => {
                let r = a - b;
                r.is_finite().then(|| ConstVal::Float(r, ty.clone()))
            }
            BinaryOp::Mul => {
                let r = a * b;
                r.is_finite().then(|| ConstVal::Float(r, ty.clone()))
            }
            BinaryOp::Div => {
                let r = a / b;
                r.is_finite().then(|| ConstVal::Float(r, ty.clone()))
            }
            BinaryOp::Rem => {
                let r = a % b;
                r.is_finite().then(|| ConstVal::Float(r, ty.clone()))
            }
            BinaryOp::Eq => Some(ConstVal::Bool(a == b)),
            BinaryOp::Ne => Some(ConstVal::Bool(a != b)),
            BinaryOp::Lt => Some(ConstVal::Bool(a < b)),
            BinaryOp::Le => Some(ConstVal::Bool(a <= b)),
            BinaryOp::Gt => Some(ConstVal::Bool(a > b)),
            BinaryOp::Ge => Some(ConstVal::Bool(a >= b)),
            _ => None,
        }
    }
}

pub(crate) fn fold_unary_const(
    op: UnaryOp,
    val: &ConstVal,
    overflow_checks: bool,
) -> Option<ConstVal> {
    match (op, val) {
        (UnaryOp::Neg, ConstVal::Int(v, ty)) => {
            if overflow_checks {
                checked_neg_int(*v, ty).map(|r| ConstVal::Int(r, ty.clone()))
            } else {
                Some(ConstVal::Int(wrapping_neg_int(*v, ty), ty.clone()))
            }
        }
        (UnaryOp::Not, ConstVal::Bool(b)) => Some(ConstVal::Bool(!*b)),
        (UnaryOp::Neg, ConstVal::Float(f, ty)) => {
            let nf = if *ty == Type::F32 {
                (-(*f as f32)) as f64
            } else {
                -*f
            };
            nf.is_finite().then(|| ConstVal::Float(nf, ty.clone()))
        }
        (UnaryOp::BitNot | UnaryOp::Not, ConstVal::Int(v, ty)) if ty.is_integer() => {
            Some(ConstVal::Int(normalize_int(!normalize_int(*v, ty), ty), ty.clone()))
        }
        _ => None,
    }
}

pub(crate) fn fold_binary_const(
    op: BinaryOp,
    lhs: &ConstVal,
    rhs: &ConstVal,
    overflow_checks: bool,
) -> Option<ConstVal> {
    match (lhs, rhs) {
        (ConstVal::Int(a, ty), ConstVal::Int(b, _)) => {
            let is_unsigned = ty.is_unsigned() || *ty == Type::Char;
            let bit_width = int_bit_width(ty).unwrap_or(64);
            match op {
                BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul => {
                    if overflow_checks {
                        checked_binop_int(op, *a, *b, ty).map(|res| ConstVal::Int(res, ty.clone()))
                    } else {
                        wrapping_binop_int(op, *a, *b, ty)
                            .map(|res| ConstVal::Int(res, ty.clone()))
                    }
                }
                BinaryOp::Div => {
                    if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        let ub = as_unsigned_width(*b, ty);
                        ua.checked_div(ub)
                            .map(|q| ConstVal::Int(normalize_int(q as i64, ty), ty.clone()))
                    } else {
                        let sa = normalize_int(*a, ty);
                        let sb = normalize_int(*b, ty);
                        if sb != 0 && !(signed_min_for_type(ty) == Some(sa) && sb == -1) {
                            Some(ConstVal::Int(
                                normalize_int(sa.wrapping_div(sb), ty),
                                ty.clone(),
                            ))
                        } else {
                            None
                        }
                    }
                }
                BinaryOp::Rem => {
                    if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        let ub = as_unsigned_width(*b, ty);
                        if ub != 0 {
                            Some(ConstVal::Int(
                                normalize_int((ua % ub) as i64, ty),
                                ty.clone(),
                            ))
                        } else {
                            None
                        }
                    } else {
                        let sa = normalize_int(*a, ty);
                        let sb = normalize_int(*b, ty);
                        if sb != 0 && !(signed_min_for_type(ty) == Some(sa) && sb == -1) {
                            Some(ConstVal::Int(
                                normalize_int(sa.wrapping_rem(sb), ty),
                                ty.clone(),
                            ))
                        } else {
                            None
                        }
                    }
                }
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => {
                    let res = if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        let ub = as_unsigned_width(*b, ty);
                        match op {
                            BinaryOp::Eq => ua == ub,
                            BinaryOp::Ne => ua != ub,
                            BinaryOp::Lt => ua < ub,
                            BinaryOp::Le => ua <= ub,
                            BinaryOp::Gt => ua > ub,
                            BinaryOp::Ge => ua >= ub,
                            _ => unreachable!(),
                        }
                    } else {
                        let sa = normalize_int(*a, ty);
                        let sb = normalize_int(*b, ty);
                        match op {
                            BinaryOp::Eq => sa == sb,
                            BinaryOp::Ne => sa != sb,
                            BinaryOp::Lt => sa < sb,
                            BinaryOp::Le => sa <= sb,
                            BinaryOp::Gt => sa > sb,
                            BinaryOp::Ge => sa >= sb,
                            _ => unreachable!(),
                        }
                    };
                    Some(ConstVal::Bool(res))
                }
                BinaryOp::BitAnd => {
                    let na = normalize_int(*a, ty);
                    let nb = normalize_int(*b, ty);
                    Some(ConstVal::Int(normalize_int(na & nb, ty), ty.clone()))
                }
                BinaryOp::BitOr => {
                    let na = normalize_int(*a, ty);
                    let nb = normalize_int(*b, ty);
                    Some(ConstVal::Int(normalize_int(na | nb, ty), ty.clone()))
                }
                BinaryOp::BitXor => {
                    let na = normalize_int(*a, ty);
                    let nb = normalize_int(*b, ty);
                    Some(ConstVal::Int(normalize_int(na ^ nb, ty), ty.clone()))
                }
                BinaryOp::Shl => {
                    let sh = (*b as u32) & (bit_width - 1);
                    let na = normalize_int(*a, ty);
                    Some(ConstVal::Int(
                        normalize_int(na.wrapping_shl(sh), ty),
                        ty.clone(),
                    ))
                }
                BinaryOp::Shr => {
                    let sh = (*b as u32) & (bit_width - 1);
                    if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        Some(ConstVal::Int(
                            normalize_int((ua >> sh) as i64, ty),
                            ty.clone(),
                        ))
                    } else {
                        let sa = normalize_int(*a, ty);
                        Some(ConstVal::Int(
                            normalize_int(sa.wrapping_shr(sh), ty),
                            ty.clone(),
                        ))
                    }
                }
                _ => None,
            }
        }
        (ConstVal::Float(a, ty), ConstVal::Float(b, _)) => fold_float_binop(op, *a, *b, ty),
        (ConstVal::Bool(a), ConstVal::Bool(b)) => match op {
            BinaryOp::And => Some(ConstVal::Bool(*a && *b)),
            BinaryOp::Or => Some(ConstVal::Bool(*a || *b)),
            BinaryOp::Eq => Some(ConstVal::Bool(a == b)),
            BinaryOp::Ne => Some(ConstVal::Bool(a != b)),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn fold_cast_const(val: &ConstVal, target_ty: &Type) -> Option<ConstVal> {
    match val {
        ConstVal::Int(v, src_ty) => {
            if target_ty.is_integer() || *target_ty == Type::Char {
                let raw = if src_ty.is_unsigned() || *src_ty == Type::Char {
                    as_unsigned_width(*v, src_ty) as i64
                } else {
                    normalize_int(*v, src_ty)
                };
                Some(ConstVal::Int(
                    normalize_int(raw, target_ty),
                    target_ty.clone(),
                ))
            } else if *target_ty == Type::F32 {
                let f = if src_ty.is_unsigned() || *src_ty == Type::Char {
                    as_unsigned_width(*v, src_ty) as f32
                } else {
                    normalize_int(*v, src_ty) as f32
                };
                f.is_finite().then_some(ConstVal::Float(f as f64, Type::F32))
            } else if *target_ty == Type::F64 {
                let f = if src_ty.is_unsigned() || *src_ty == Type::Char {
                    as_unsigned_width(*v, src_ty) as f64
                } else {
                    normalize_int(*v, src_ty) as f64
                };
                f.is_finite().then_some(ConstVal::Float(f, Type::F64))
            } else {
                None
            }
        }
        ConstVal::Bool(b) => {
            if target_ty.is_integer() {
                Some(ConstVal::Int(if *b { 1 } else { 0 }, target_ty.clone()))
            } else if *target_ty == Type::Bool {
                Some(ConstVal::Bool(*b))
            } else {
                None
            }
        }
        ConstVal::Float(f, src_ty) => {
            if *target_ty == Type::F32 {
                let r = *f as f32;
                r.is_finite().then_some(ConstVal::Float(r as f64, Type::F32))
            } else if *target_ty == Type::F64 {
                let r = if *src_ty == Type::F32 {
                    (*f as f32) as f64
                } else {
                    *f
                };
                r.is_finite().then_some(ConstVal::Float(r, Type::F64))
            } else {
                None
            }
        }
        ConstVal::Unit => None,
    }
}

fn as_unsigned_width(v: i64, ty: &Type) -> u64 {
    match ty {
        Type::U8 => (v as u8) as u64,
        Type::U16 => (v as u16) as u64,
        Type::U32 | Type::Char => (v as u32) as u64,
        Type::U64 => v as u64,
        _ => v as u64,
    }
}

fn signed_min_for_type(ty: &Type) -> Option<i64> {
    match ty {
        Type::I8 => Some(i8::MIN as i64),
        Type::I16 => Some(i16::MIN as i64),
        Type::I32 => Some(i32::MIN as i64),
        Type::I64 => Some(i64::MIN),
        _ => None,
    }
}

fn wrapping_neg_int(v: i64, ty: &Type) -> i64 {
    normalize_int(normalize_int(v, ty).wrapping_neg(), ty)
}

fn wrapping_binop_int(op: BinaryOp, a: i64, b: i64, ty: &Type) -> Option<i64> {
    let a = normalize_int(a, ty);
    let b = normalize_int(b, ty);
    let res = match op {
        BinaryOp::Add => a.wrapping_add(b),
        BinaryOp::Sub => a.wrapping_sub(b),
        BinaryOp::Mul => a.wrapping_mul(b),
        _ => return None,
    };
    Some(normalize_int(res, ty))
}

fn checked_neg_int(v: i64, ty: &Type) -> Option<i64> {
    match ty {
        Type::I8 => (v as i8).checked_neg().map(|r| r as i64),
        Type::I16 => (v as i16).checked_neg().map(|r| r as i64),
        Type::I32 => (v as i32).checked_neg().map(|r| r as i64),
        Type::I64 => v.checked_neg(),
        Type::U8 | Type::U16 | Type::U32 | Type::U64 => {
            if as_unsigned_width(v, ty) == 0 {
                Some(0)
            } else {
                None
            }
        }
        _ => v.checked_neg(),
    }
}

fn checked_binop_int(op: BinaryOp, a: i64, b: i64, ty: &Type) -> Option<i64> {
    match (op, ty) {
        (BinaryOp::Add, Type::I8) => (a as i8).checked_add(b as i8).map(|r| r as i64),
        (BinaryOp::Sub, Type::I8) => (a as i8).checked_sub(b as i8).map(|r| r as i64),
        (BinaryOp::Mul, Type::I8) => (a as i8).checked_mul(b as i8).map(|r| r as i64),
        (BinaryOp::Add, Type::U8) => (a as u8).checked_add(b as u8).map(|r| r as i64),
        (BinaryOp::Sub, Type::U8) => (a as u8).checked_sub(b as u8).map(|r| r as i64),
        (BinaryOp::Mul, Type::U8) => (a as u8).checked_mul(b as u8).map(|r| r as i64),
        (BinaryOp::Add, Type::I16) => (a as i16).checked_add(b as i16).map(|r| r as i64),
        (BinaryOp::Sub, Type::I16) => (a as i16).checked_sub(b as i16).map(|r| r as i64),
        (BinaryOp::Mul, Type::I16) => (a as i16).checked_mul(b as i16).map(|r| r as i64),
        (BinaryOp::Add, Type::U16) => (a as u16).checked_add(b as u16).map(|r| r as i64),
        (BinaryOp::Sub, Type::U16) => (a as u16).checked_sub(b as u16).map(|r| r as i64),
        (BinaryOp::Mul, Type::U16) => (a as u16).checked_mul(b as u16).map(|r| r as i64),
        (BinaryOp::Add, Type::I32) => (a as i32).checked_add(b as i32).map(|r| r as i64),
        (BinaryOp::Sub, Type::I32) => (a as i32).checked_sub(b as i32).map(|r| r as i64),
        (BinaryOp::Mul, Type::I32) => (a as i32).checked_mul(b as i32).map(|r| r as i64),
        (BinaryOp::Add, Type::U32) => (a as u32).checked_add(b as u32).map(|r| r as i64),
        (BinaryOp::Sub, Type::U32) => (a as u32).checked_sub(b as u32).map(|r| r as i64),
        (BinaryOp::Mul, Type::U32) => (a as u32).checked_mul(b as u32).map(|r| r as i64),
        (BinaryOp::Add, Type::U64) => (a as u64).checked_add(b as u64).map(|r| r as i64),
        (BinaryOp::Sub, Type::U64) => (a as u64).checked_sub(b as u64).map(|r| r as i64),
        (BinaryOp::Mul, Type::U64) => (a as u64).checked_mul(b as u64).map(|r| r as i64),
        (BinaryOp::Add, _) => a.checked_add(b),
        (BinaryOp::Sub, _) => a.checked_sub(b),
        (BinaryOp::Mul, _) => a.checked_mul(b),
        _ => None,
    }
}

fn fold_and_simplify_rvalue(rval: &mut Rvalue, locals: &[LocalDecl], overflow_checks: bool) -> bool {
    match rval {
        Rvalue::Unary(UnaryOp::Neg, Operand::ConstInt(v, ty)) => {
            if overflow_checks {
                if let Some(res) = checked_neg_int(*v, ty) {
                    *rval = Rvalue::Use(Operand::ConstInt(res, ty.clone()));
                    return true;
                }
                return false;
            }
            *rval = Rvalue::Use(Operand::ConstInt(wrapping_neg_int(*v, ty), ty.clone()));
            return true;
        }
        Rvalue::Unary(UnaryOp::Not, Operand::ConstBool(b)) => {
            *rval = Rvalue::Use(Operand::ConstBool(!*b));
            return true;
        }
        Rvalue::Unary(UnaryOp::BitNot | UnaryOp::Not, Operand::ConstInt(v, ty))
            if ty.is_integer() =>
        {
            *rval = Rvalue::Use(Operand::ConstInt(
                normalize_int(!normalize_int(*v, ty), ty),
                ty.clone(),
            ));
            return true;
        }
        Rvalue::Unary(UnaryOp::Neg, Operand::ConstFloat(f, ty)) => {
            *rval = Rvalue::Use(Operand::ConstFloat(-*f, ty.clone()));
            return true;
        }
        Rvalue::Binary(op, Operand::ConstInt(a, ty), Operand::ConstInt(b, _)) => {
            let is_unsigned = ty.is_unsigned();
            let bit_width = int_bit_width(ty).unwrap_or(64);
            let folded = match op {
                BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul => {
                    if overflow_checks {
                        checked_binop_int(*op, *a, *b, ty)
                            .map(|res| Operand::ConstInt(res, ty.clone()))
                    } else {
                        wrapping_binop_int(*op, *a, *b, ty)
                            .map(|res| Operand::ConstInt(res, ty.clone()))
                    }
                }
                BinaryOp::Div => {
                    if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        let ub = as_unsigned_width(*b, ty);
                        ua.checked_div(ub)
                            .map(|q| Operand::ConstInt(normalize_int(q as i64, ty), ty.clone()))
                    } else {
                        let sa = normalize_int(*a, ty);
                        let sb = normalize_int(*b, ty);
                        if sb != 0 && !(signed_min_for_type(ty) == Some(sa) && sb == -1) {
                            Some(Operand::ConstInt(
                                normalize_int(sa.wrapping_div(sb), ty),
                                ty.clone(),
                            ))
                        } else {
                            None
                        }
                    }
                }
                BinaryOp::Rem => {
                    if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        let ub = as_unsigned_width(*b, ty);
                        if ub != 0 {
                            Some(Operand::ConstInt(
                                normalize_int((ua % ub) as i64, ty),
                                ty.clone(),
                            ))
                        } else {
                            None
                        }
                    } else {
                        let sa = normalize_int(*a, ty);
                        let sb = normalize_int(*b, ty);
                        if sb != 0 && !(signed_min_for_type(ty) == Some(sa) && sb == -1) {
                            Some(Operand::ConstInt(
                                normalize_int(sa.wrapping_rem(sb), ty),
                                ty.clone(),
                            ))
                        } else {
                            None
                        }
                    }
                }
                BinaryOp::Eq | BinaryOp::Ne | BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                    let res = if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        let ub = as_unsigned_width(*b, ty);
                        match op {
                            BinaryOp::Eq => ua == ub,
                            BinaryOp::Ne => ua != ub,
                            BinaryOp::Lt => ua < ub,
                            BinaryOp::Le => ua <= ub,
                            BinaryOp::Gt => ua > ub,
                            BinaryOp::Ge => ua >= ub,
                            _ => unreachable!(),
                        }
                    } else {
                        let sa = normalize_int(*a, ty);
                        let sb = normalize_int(*b, ty);
                        match op {
                            BinaryOp::Eq => sa == sb,
                            BinaryOp::Ne => sa != sb,
                            BinaryOp::Lt => sa < sb,
                            BinaryOp::Le => sa <= sb,
                            BinaryOp::Gt => sa > sb,
                            BinaryOp::Ge => sa >= sb,
                            _ => unreachable!(),
                        }
                    };
                    Some(Operand::ConstBool(res))
                }
                BinaryOp::BitAnd => {
                    let na = normalize_int(*a, ty);
                    let nb = normalize_int(*b, ty);
                    Some(Operand::ConstInt(normalize_int(na & nb, ty), ty.clone()))
                }
                BinaryOp::BitOr => {
                    let na = normalize_int(*a, ty);
                    let nb = normalize_int(*b, ty);
                    Some(Operand::ConstInt(normalize_int(na | nb, ty), ty.clone()))
                }
                BinaryOp::BitXor => {
                    let na = normalize_int(*a, ty);
                    let nb = normalize_int(*b, ty);
                    Some(Operand::ConstInt(normalize_int(na ^ nb, ty), ty.clone()))
                }
                BinaryOp::Shl => {
                    let sh = (*b as u32) & (bit_width - 1);
                    let na = normalize_int(*a, ty);
                    Some(Operand::ConstInt(
                        normalize_int(na.wrapping_shl(sh), ty),
                        ty.clone(),
                    ))
                }
                BinaryOp::Shr => {
                    let sh = (*b as u32) & (bit_width - 1);
                    if is_unsigned {
                        let ua = as_unsigned_width(*a, ty);
                        Some(Operand::ConstInt(
                            normalize_int((ua >> sh) as i64, ty),
                            ty.clone(),
                        ))
                    } else {
                        let sa = normalize_int(*a, ty);
                        Some(Operand::ConstInt(
                            normalize_int(sa.wrapping_shr(sh), ty),
                            ty.clone(),
                        ))
                    }
                }
                _ => None,
            };
            if let Some(opnd) = folded {
                *rval = Rvalue::Use(opnd);
                return true;
            }
        }
        Rvalue::Binary(op, Operand::ConstFloat(a, ty), Operand::ConstFloat(b, _)) => {
            if let Some(folded) = fold_float_binop(*op, *a, *b, ty) {
                *rval = Rvalue::Use(folded.to_mir_operand());
                return true;
            }
        }
        Rvalue::Binary(op, Operand::ConstBool(a), Operand::ConstBool(b)) => {
            let folded = match op {
                BinaryOp::And => Some(Operand::ConstBool(*a && *b)),
                BinaryOp::Or => Some(Operand::ConstBool(*a || *b)),
                BinaryOp::Eq => Some(Operand::ConstBool(a == b)),
                BinaryOp::Ne => Some(Operand::ConstBool(a != b)),
                _ => None,
            };
            if let Some(opnd) = folded {
                *rval = Rvalue::Use(opnd);
                return true;
            }
        }
        // Algebraic identities & strength reduction
        Rvalue::Binary(op, lhs, rhs) => {
            // rhs is constant int
            if let Operand::ConstInt(v, ty) = rhs {
                let ty = ty.clone();
                let v = normalize_int(*v, &ty);
                let bit_width = int_bit_width(&ty).unwrap_or(64);
                match op {
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::BitOr | BinaryOp::BitXor | BinaryOp::Shl | BinaryOp::Shr if v == 0 => {
                        *rval = Rvalue::Use(lhs.clone());
                        return true;
                    }
                    BinaryOp::Mul | BinaryOp::Div if v == 1 => {
                        *rval = Rvalue::Use(lhs.clone());
                        return true;
                    }
                    BinaryOp::Mul | BinaryOp::BitAnd if v == 0 => {
                        *rval = Rvalue::Use(Operand::ConstInt(0, ty));
                        return true;
                    }
                    BinaryOp::Mul if !overflow_checks && v > 1 && (v as u64).is_power_of_two() => {
                        let shift = v.trailing_zeros();
                        if shift < bit_width {
                            *rval = Rvalue::Binary(
                                BinaryOp::Shl,
                                lhs.clone(),
                                Operand::ConstInt(shift as i64, ty),
                            );
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            // lhs is constant int (commutative ops)
            if let Operand::ConstInt(v, ty) = lhs {
                let ty = ty.clone();
                let v = normalize_int(*v, &ty);
                let bit_width = int_bit_width(&ty).unwrap_or(64);
                match op {
                    BinaryOp::Add | BinaryOp::BitOr | BinaryOp::BitXor if v == 0 => {
                        *rval = Rvalue::Use(rhs.clone());
                        return true;
                    }
                    BinaryOp::Mul if v == 1 => {
                        *rval = Rvalue::Use(rhs.clone());
                        return true;
                    }
                    BinaryOp::Mul | BinaryOp::BitAnd if v == 0 => {
                        *rval = Rvalue::Use(Operand::ConstInt(0, ty));
                        return true;
                    }
                    BinaryOp::Mul if !overflow_checks && v > 1 && (v as u64).is_power_of_two() => {
                        let shift = v.trailing_zeros();
                        if shift < bit_width {
                            *rval = Rvalue::Binary(
                                BinaryOp::Shl,
                                rhs.clone(),
                                Operand::ConstInt(shift as i64, ty),
                            );
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            // Boolean identities
            if let Operand::ConstBool(b) = rhs {
                match (*op, *b) {
                    (BinaryOp::And, true) | (BinaryOp::Or, false) => {
                        *rval = Rvalue::Use(lhs.clone());
                        return true;
                    }
                    (BinaryOp::And, false) => {
                        *rval = Rvalue::Use(Operand::ConstBool(false));
                        return true;
                    }
                    (BinaryOp::Or, true) => {
                        *rval = Rvalue::Use(Operand::ConstBool(true));
                        return true;
                    }
                    _ => {}
                }
            }
            if let Operand::ConstBool(b) = lhs {
                match (*op, *b) {
                    (BinaryOp::And, true) | (BinaryOp::Or, false) => {
                        *rval = Rvalue::Use(rhs.clone());
                        return true;
                    }
                    (BinaryOp::And, false) => {
                        *rval = Rvalue::Use(Operand::ConstBool(false));
                        return true;
                    }
                    (BinaryOp::Or, true) => {
                        *rval = Rvalue::Use(Operand::ConstBool(true));
                        return true;
                    }
                    _ => {}
                }
            }
            // x - x == 0, x ^ x == 0 for integer copy locals (never fold float x - x since Inf - Inf == NaN)
            if let (Operand::Copy(Place::Local(a)), Operand::Copy(Place::Local(b))) = (&*lhs, &*rhs) {
                if a == b {
                    if let Some(ty) = operand_type(lhs, locals) {
                        if !matches!(ty, Type::F32 | Type::F64) {
                            match *op {
                                BinaryOp::Sub | BinaryOp::BitXor => {
                                    *rval = Rvalue::Use(Operand::ConstInt(0, ty));
                                    return true;
                                }
                                BinaryOp::BitAnd | BinaryOp::BitOr => {
                                    *rval = Rvalue::Use(lhs.clone());
                                    return true;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    false
}

fn resolve_env(op: &Operand, env: &HashMap<LocalId, Operand>, locals: &[LocalDecl]) -> Option<Operand> {
    let lid = match op {
        Operand::Copy(Place::Local(l)) => *l,
        Operand::Move(l) if locals.get(*l).map(|d| d.ty.is_copy()).unwrap_or(false) => *l,
        _ => return None,
    };
    let mut cur = env.get(&lid)?.clone();
    for _ in 0..4 {
        match &cur {
            Operand::Copy(Place::Local(next)) => {
                if *next == lid {
                    break;
                }
                if let Some(deeper) = env.get(next) {
                    cur = deeper.clone();
                } else {
                    break;
                }
            }
            _ => break,
        }
    }
    Some(cur)
}

fn subst_operand(op: &mut Operand, env: &HashMap<LocalId, Operand>, locals: &[LocalDecl]) -> bool {
    if let Some(rep) = resolve_env(op, env, locals) {
        *op = rep;
        return true;
    }
    if let Operand::Copy(place) = op {
        return subst_place_indices(place, env, locals);
    }
    false
}

fn subst_place_indices(place: &mut Place, env: &HashMap<LocalId, Operand>, locals: &[LocalDecl]) -> bool {
    match place {
        Place::Local(_) | Place::Static(_) | Place::Deref(_) => false,
        Place::Field { base, .. } => subst_place_indices(base, env, locals),
        Place::Index { base, index, .. } => {
            let c1 = subst_place_indices(base, env, locals);
            let c2 = subst_operand(index, env, locals);
            c1 || c2
        }
    }
}

fn invalidate_local(env: &mut HashMap<LocalId, Operand>, target: LocalId) {
    env.remove(&target);
    env.retain(|_, val| !matches!(val, Operand::Copy(Place::Local(l)) | Operand::Move(l) if *l == target));
}

fn place_root_local_opt(place: &Place) -> Option<LocalId> {
    match place {
        Place::Local(l) | Place::Deref(l) => Some(*l),
        Place::Static(_) => None,
        Place::Field { base, .. } | Place::Index { base, .. } => place_root_local_opt(base),
    }
}

fn propagate_copies_and_consts(func: &mut MirFunction, addr_taken: &[bool]) -> bool {
    let mut changed = false;
    let locals = &func.locals;

    for bb in &mut func.blocks {
        let mut env: HashMap<LocalId, Operand> = HashMap::new();

        for stmt in &mut bb.stmts {
            match stmt {
                MirStmt::Drop { place, .. } => {
                    if subst_place_indices(place, &env, locals) {
                        changed = true;
                    }
                    if let Some(lid) = place_root_local_opt(place) {
                        invalidate_local(&mut env, lid);
                    }
                }
                MirStmt::Call { dest, args, .. } => {
                    for arg in args.iter_mut() {
                        if subst_operand(arg, &env, locals) {
                            changed = true;
                        }
                    }
                    if let Some(d) = *dest {
                        invalidate_local(&mut env, d);
                    }
                }
                MirStmt::CallIndirect {
                    dest, callee, args, ..
                } => {
                    if subst_operand(callee, &env, locals) {
                        changed = true;
                    }
                    for arg in args.iter_mut() {
                        if subst_operand(arg, &env, locals) {
                            changed = true;
                        }
                    }
                    if let Some(d) = *dest {
                        invalidate_local(&mut env, d);
                    }
                }
                MirStmt::BoundsCheck { index, .. } => {
                    if subst_operand(index, &env, locals) {
                        changed = true;
                    }
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    ..
                } => {
                    if subst_operand(base_ptr, &env, locals) {
                        changed = true;
                    }
                    if subst_operand(offset, &env, locals) {
                        changed = true;
                    }
                    if let Some(m) = mask {
                        if subst_operand(m, &env, locals) {
                            changed = true;
                        }
                    }
                    if subst_operand(value, &env, locals) {
                        changed = true;
                    }
                }
                MirStmt::Assign(place, rval) => {
                    if subst_place_indices(place, &env, locals) {
                        changed = true;
                    }
                    match rval {
                        Rvalue::Use(op) | Rvalue::Unary(_, op) | Rvalue::Cast(op, _) | Rvalue::BoxNew { value: op, .. } | Rvalue::ArrayRepeat { value: op, .. } => {
                            if subst_operand(op, &env, locals) {
                                changed = true;
                            }
                        }
                        Rvalue::Binary(_, l, r) => {
                            if subst_operand(l, &env, locals) {
                                changed = true;
                            }
                            if subst_operand(r, &env, locals) {
                                changed = true;
                            }
                        }
                        Rvalue::Ref { place: rp, .. } => {
                            if subst_place_indices(rp, &env, locals) {
                                changed = true;
                            }
                        }
                        Rvalue::StructInit { fields, .. } => {
                            for (_, fop) in fields.iter_mut() {
                                if subst_operand(fop, &env, locals) {
                                    changed = true;
                                }
                            }
                        }
                        Rvalue::ArrayInit { elems, .. } => {
                            for e in elems.iter_mut() {
                                if subst_operand(e, &env, locals) {
                                    changed = true;
                                }
                            }
                        }
                        Rvalue::SimdOp(sop) => {
                            if subst_simd_op(sop, &env, locals) {
                                changed = true;
                            }
                        }
                    }

                    // Update env based on written place
                    match place {
                        Place::Local(dst) => {
                            let dst = *dst;
                            invalidate_local(&mut env, dst);
                            if !addr_taken[dst] && locals[dst].ty.is_copy() && is_scalar_type(&locals[dst].ty) {
                                if let Rvalue::Use(op) = rval {
                                    match op {
                                        Operand::ConstInt(_, _) | Operand::ConstBool(_) | Operand::ConstFloat(_, _) => {
                                            env.insert(dst, op.clone());
                                        }
                                        Operand::Copy(Place::Local(src)) | Operand::Move(src)
                                            if *src != dst
                                                && !addr_taken[*src]
                                                && locals[*src].ty.is_copy()
                                                && is_scalar_type(&locals[*src].ty) =>
                                        {
                                            env.insert(dst, Operand::Copy(Place::Local(*src)));
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        _ => {
                            let root = place_root_local(place);
                            invalidate_local(&mut env, root);
                        }
                    }
                }
            }
        }

        // Substitute in terminator
        match &mut bb.terminator {
            Terminator::Branch { cond, .. } => {
                if subst_operand(cond, &env, locals) {
                    changed = true;
                }
            }
            Terminator::Return(Some(op)) => {
                if subst_operand(op, &env, locals) {
                    changed = true;
                }
            }
            _ => {}
        }
    }

    changed
}

pub(crate) fn is_scalar_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::I8
            | Type::U8
            | Type::I16
            | Type::U16
            | Type::I32
            | Type::U32
            | Type::I64
            | Type::U64
            | Type::F32
            | Type::F64
            | Type::Bool
            | Type::Char
            | Type::Unit
            | Type::Ref { .. }
            | Type::RawPtr { .. }
            | Type::Box(_)
    )
}

fn visit_place_reads(place: &Place, reads: &mut [usize], is_write_target: bool) {
    match place {
        Place::Local(lid) => {
            if !is_write_target && *lid < reads.len() {
                reads[*lid] += 1;
            }
        }
        Place::Static(_) => {}
        Place::Deref(lid) => {
            if *lid < reads.len() {
                reads[*lid] += 1;
            }
        }
        Place::Field {
            base, through_ptr, ..
        } => {
            visit_place_reads(base, reads, is_write_target && !*through_ptr);
        }
        Place::Index {
            base,
            index,
            through_ptr,
            ..
        } => {
            visit_place_reads(base, reads, is_write_target && !*through_ptr);
            visit_operand_reads(index, reads);
        }
    }
}

fn visit_operand_reads(op: &Operand, reads: &mut [usize]) {
    match op {
        Operand::Copy(place) => visit_place_reads(place, reads, false),
        Operand::Move(lid) if *lid < reads.len() => {
            reads[*lid] += 1;
        }
        _ => {}
    }
}

fn count_local_reads(func: &MirFunction) -> Vec<usize> {
    let mut reads = vec![0usize; func.locals.len()];

    for bb in &func.blocks {
        for stmt in &bb.stmts {
            match stmt {
                MirStmt::Drop { place, .. } => {
                    visit_place_reads(place, &mut reads, false);
                }
                MirStmt::Call { args, .. } => {
                    for a in args {
                        visit_operand_reads(a, &mut reads);
                    }
                }
                MirStmt::CallIndirect { callee, args, .. } => {
                    visit_operand_reads(callee, &mut reads);
                    for a in args {
                        visit_operand_reads(a, &mut reads);
                    }
                }
                MirStmt::BoundsCheck { index, .. } => {
                    visit_operand_reads(index, &mut reads);
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    ..
                } => {
                    visit_operand_reads(base_ptr, &mut reads);
                    visit_operand_reads(offset, &mut reads);
                    if let Some(m) = mask {
                        visit_operand_reads(m, &mut reads);
                    }
                    visit_operand_reads(value, &mut reads);
                }
                MirStmt::Assign(place, rval) => {
                    visit_place_reads(place, &mut reads, true);
                    match rval {
                        Rvalue::Use(op) | Rvalue::Unary(_, op) | Rvalue::Cast(op, _) | Rvalue::BoxNew { value: op, .. } | Rvalue::ArrayRepeat { value: op, .. } => {
                            visit_operand_reads(op, &mut reads);
                        }
                        Rvalue::Binary(_, l, r) => {
                            visit_operand_reads(l, &mut reads);
                            visit_operand_reads(r, &mut reads);
                        }
                        Rvalue::Ref { place: rp, .. } => {
                            visit_place_reads(rp, &mut reads, false);
                        }
                        Rvalue::StructInit { fields, .. } => {
                            for (_, fop) in fields {
                                visit_operand_reads(fop, &mut reads);
                            }
                        }
                        Rvalue::ArrayInit { elems, .. } => {
                            for e in elems {
                                visit_operand_reads(e, &mut reads);
                            }
                        }
                        Rvalue::SimdOp(sop) => {
                            visit_simd_op_reads(sop, &mut reads);
                        }
                    }
                }
            }
        }
        match &bb.terminator {
            Terminator::Branch { cond, .. } => visit_operand_reads(cond, &mut reads),
            Terminator::Return(Some(op)) => visit_operand_reads(op, &mut reads),
            _ => {}
        }
    }

    reads
}

fn place_references_local(place: &Place, target: LocalId) -> bool {
    if place_root_local(place) == target {
        return true;
    }
    match place {
        Place::Local(_) | Place::Static(_) | Place::Deref(_) => false,
        Place::Field { base, .. } => place_references_local(base, target),
        Place::Index { base, index, .. } => {
            place_references_local(base, target) || operand_references_local(index, target)
        }
    }
}

fn operand_references_local(op: &Operand, target: LocalId) -> bool {
    match op {
        Operand::Copy(place) => place_references_local(place, target),
        Operand::Move(lid) => *lid == target,
        _ => false,
    }
}

fn rvalue_reads_local(rval: &Rvalue, target: LocalId) -> bool {
    match rval {
        Rvalue::StructInit { fields, .. } => fields
            .iter()
            .any(|(_, op)| operand_references_local(op, target)),
        Rvalue::ArrayInit { elems, .. } => {
            elems.iter().any(|op| operand_references_local(op, target))
        }
        Rvalue::ArrayRepeat { value, .. } => operand_references_local(value, target),
        _ => false,
    }
}

fn coalesce_temps(func: &mut MirFunction, addr_taken: &[bool]) -> bool {
    let reads = count_local_reads(func);
    let mut changed = false;

    for bb in &mut func.blocks {
        let mut i = 0;
        while i + 1 < bb.stmts.len() {
            let can_coalesce = match (&bb.stmts[i], &bb.stmts[i + 1]) {
                (
                    MirStmt::Assign(Place::Local(tmp), rval),
                    MirStmt::Assign(Place::Local(dst), Rvalue::Use(Operand::Copy(Place::Local(src)) | Operand::Move(src))),
                ) if *tmp == *src
                    && *tmp != *dst
                    && !addr_taken[*tmp]
                    && reads[*tmp] == 1
                    && func.locals[*tmp].ty == func.locals[*dst].ty
                    && (is_scalar_type(&func.locals[*dst].ty)
                        || (matches!(
                            rval,
                            Rvalue::ArrayRepeat { .. }
                                | Rvalue::ArrayInit { .. }
                                | Rvalue::StructInit { .. }
                        ) && !addr_taken[*dst]
                            && !rvalue_reads_local(rval, *dst))) =>
                {
                    true
                }
                (
                    MirStmt::Call { dest: Some(tmp), args, .. },
                    MirStmt::Assign(Place::Local(dst), Rvalue::Use(Operand::Copy(Place::Local(src)) | Operand::Move(src))),
                ) if *tmp == *src
                    && *tmp != *dst
                    && !addr_taken[*tmp]
                    && reads[*tmp] == 1
                    && func.locals[*tmp].ty == func.locals[*dst].ty
                    && (is_scalar_type(&func.locals[*dst].ty)
                        || (!addr_taken[*dst]
                            && !args.iter().any(|a| operand_references_local(a, *dst)))) =>
                {
                    true
                }
                _ => false,
            };

            if can_coalesce {
                let dst_lid = match &bb.stmts[i + 1] {
                    MirStmt::Assign(Place::Local(dst), _) => *dst,
                    _ => unreachable!(),
                };
                match &mut bb.stmts[i] {
                    MirStmt::Assign(Place::Local(tmp), _) => *tmp = dst_lid,
                    MirStmt::Call { dest: Some(tmp), .. } => *tmp = dst_lid,
                    _ => unreachable!(),
                }
                bb.stmts.remove(i + 1);
                changed = true;
            } else {
                i += 1;
            }
        }
    }

    changed
}

fn is_pure_rvalue(rval: &Rvalue, overflow_checks: bool, locals: &[LocalDecl]) -> bool {
    match rval {
        Rvalue::BoxNew { .. } => false,
        Rvalue::Binary(BinaryOp::Div | BinaryOp::Rem, _, _) => false,
        Rvalue::Binary(BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul, lhs, _) if overflow_checks => {
            !matches!(operand_type(lhs, locals), Some(Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32 | Type::I64 | Type::U64) | None)
        }
        Rvalue::Unary(UnaryOp::Neg, inner) if overflow_checks => {
            !matches!(operand_type(inner, locals), Some(Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32 | Type::I64 | Type::U64) | None)
        }
        Rvalue::SimdOp(sop)
            if matches!(
                sop.as_ref(),
                SimdOp::Load { .. } | SimdOp::MaskedLoad { .. }
            ) =>
        {
            false
        }
        _ => true,
    }
}

fn eliminate_dead_stores(func: &mut MirFunction, addr_taken: &[bool], overflow_checks: bool) -> bool {
    let reads = count_local_reads(func);
    let mut changed = false;

    for bb in &mut func.blocks {
        let before = bb.stmts.len();
        bb.stmts.retain(|stmt| {
            !matches!(
                stmt,
                MirStmt::Assign(Place::Local(lid), rval)
                    if reads[*lid] == 0
                        && !addr_taken[*lid]
                        && is_pure_rvalue(rval, overflow_checks, &func.locals)
            )
        });
        if bb.stmts.len() != before {
            changed = true;
        }
    }

    changed
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RangeFact {
    /// Provably `>= 0` (always true for unsigned integers).
    nonneg: bool,
    /// Provably `< upper_excl` (as unsigned value when `nonneg == true`, or signed upper bound).
    upper_excl: Option<u64>,
}

impl RangeFact {
    fn unknown(is_unsigned: bool) -> Self {
        Self {
            nonneg: is_unsigned,
            upper_excl: None,
        }
    }

    fn join(a: Self, b: Self) -> Self {
        let nonneg = a.nonneg && b.nonneg;
        let upper_excl = match (a.upper_excl, b.upper_excl) {
            (Some(x), Some(y)) => Some(x.max(y)),
            _ => None,
        };
        Self { nonneg, upper_excl }
    }

    fn meet_widen(existing: Self, incoming: Self) -> Self {
        let nonneg = existing.nonneg && incoming.nonneg;
        // Widen immediately if upper bound grows on a back-edge so loops converge in O(1) passes.
        let upper_excl = match (existing.upper_excl, incoming.upper_excl) {
            (Some(a), Some(b)) if b <= a => Some(a),
            _ => None,
        };
        Self { nonneg, upper_excl }
    }
}

#[derive(Clone, Copy, Debug)]
struct CmpInfo {
    var: LocalId,
    op: BinaryOp,
    val: i64,
    is_unsigned: bool,
}

fn flip_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Gt,
        BinaryOp::Le => BinaryOp::Ge,
        BinaryOp::Gt => BinaryOp::Lt,
        BinaryOp::Ge => BinaryOp::Le,
        other => other,
    }
}

fn negate_cmp(op: BinaryOp) -> BinaryOp {
    match op {
        BinaryOp::Lt => BinaryOp::Ge,
        BinaryOp::Le => BinaryOp::Gt,
        BinaryOp::Gt => BinaryOp::Le,
        BinaryOp::Ge => BinaryOp::Lt,
        other => other,
    }
}

fn refine_fact(fact: &mut RangeFact, op: BinaryOp, val: i64, is_unsigned: bool) {
    match op {
        BinaryOp::Lt => {
            if is_unsigned {
                let bound = val as u64;
                fact.upper_excl = Some(fact.upper_excl.map_or(bound, |u| u.min(bound)));
            } else if val >= 0 {
                let bound = val as u64;
                fact.upper_excl = Some(fact.upper_excl.map_or(bound, |u| u.min(bound)));
            }
        }
        BinaryOp::Le => {
            if is_unsigned {
                if let Some(bound) = (val as u64).checked_add(1) {
                    fact.upper_excl = Some(fact.upper_excl.map_or(bound, |u| u.min(bound)));
                }
            } else if val >= 0 {
                if let Some(bound) = (val as u64).checked_add(1) {
                    fact.upper_excl = Some(fact.upper_excl.map_or(bound, |u| u.min(bound)));
                }
            }
        }
        BinaryOp::Ge => {
            if !is_unsigned && val >= 0 {
                fact.nonneg = true;
            }
        }
        BinaryOp::Gt if !is_unsigned && val >= -1 => {
            fact.nonneg = true;
        }
        _ => {}
    }
}

fn step_range_stmt(
    stmt: &MirStmt,
    state: &mut [RangeFact],
    cmp_env: &mut HashMap<LocalId, CmpInfo>,
    locals: &[LocalDecl],
    addr_taken: &[bool],
) {
    match stmt {
        MirStmt::Assign(Place::Local(lid), rval) => {
            let lid = *lid;
            cmp_env.remove(&lid);
            cmp_env.retain(|_, info| info.var != lid);

            let is_unsigned = locals.get(lid).map(|d| d.ty.is_unsigned()).unwrap_or(false);
            if addr_taken.get(lid).copied().unwrap_or(true) {
                state[lid] = RangeFact::unknown(is_unsigned);
                return;
            }

            match rval {
                Rvalue::Use(Operand::ConstInt(c, ty)) => {
                    if ty.is_unsigned() || *c >= 0 {
                        state[lid] = RangeFact {
                            nonneg: true,
                            upper_excl: (*c as u64).checked_add(1),
                        };
                    } else {
                        state[lid] = RangeFact::unknown(is_unsigned);
                    }
                }
                Rvalue::Use(Operand::Copy(Place::Local(src)) | Operand::Move(src)) => {
                    let src_unsigned = locals.get(*src).map(|d| d.ty.is_unsigned()).unwrap_or(false);
                    if src_unsigned == is_unsigned {
                        state[lid] = state[*src];
                    } else {
                        state[lid] = RangeFact::unknown(is_unsigned);
                    }
                }
                Rvalue::Binary(BinaryOp::Add, lhs, rhs) => {
                    let (src_opt, k_opt) = match (lhs, rhs) {
                        (
                            Operand::Copy(Place::Local(src)) | Operand::Move(src),
                            Operand::ConstInt(k, _),
                        )
                        | (
                            Operand::ConstInt(k, _),
                            Operand::Copy(Place::Local(src)) | Operand::Move(src),
                        ) => (Some(*src), Some(*k)),
                        _ => (None, None),
                    };
                    if let (Some(src), Some(k)) = (src_opt, k_opt) {
                        let src_unsigned =
                            locals.get(src).map(|d| d.ty.is_unsigned()).unwrap_or(false);
                        let src_fact = state[src];
                        let k_nonneg = if is_unsigned { true } else { k >= 0 };
                        let max_no_wrap = match locals.get(lid).map(|d| &d.ty) {
                            Some(Type::I8) => i8::MAX as u64,
                            Some(Type::U8) => u8::MAX as u64,
                            Some(Type::I16) => i16::MAX as u64,
                            Some(Type::U16) => u16::MAX as u64,
                            Some(Type::I32) => i32::MAX as u64,
                            Some(Type::U32) => u32::MAX as u64,
                            Some(Type::U64) => u64::MAX,
                            _ => i64::MAX as u64,
                        };
                        if src_unsigned == is_unsigned && k_nonneg && src_fact.nonneg {
                            if let Some(u) = src_fact.upper_excl {
                                let k_u64 = k as u64;
                                if u > 0
                                    && (u - 1)
                                        .checked_add(k_u64)
                                        .is_some_and(|m| m <= max_no_wrap)
                                {
                                    state[lid] = RangeFact {
                                        nonneg: true,
                                        upper_excl: u.checked_add(k_u64),
                                    };
                                    return;
                                }
                            }
                        }
                    }
                    state[lid] = RangeFact::unknown(is_unsigned);
                }
                Rvalue::Binary(BinaryOp::BitAnd, lhs, rhs) => {
                    let mask_opt = match (lhs, rhs) {
                        (_, Operand::ConstInt(k, _)) | (Operand::ConstInt(k, _), _) => Some(*k),
                        _ => None,
                    };
                    if let Some(k) = mask_opt {
                        if is_unsigned || k >= 0 {
                            state[lid] = RangeFact {
                                nonneg: true,
                                upper_excl: (k as u64).checked_add(1),
                            };
                            return;
                        }
                    }
                    state[lid] = RangeFact::unknown(is_unsigned);
                }
                Rvalue::Binary(
                    op @ (BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge),
                    lhs,
                    rhs,
                ) => {
                    match (lhs, rhs) {
                        (
                            Operand::Copy(Place::Local(var)) | Operand::Move(var),
                            Operand::ConstInt(val, ty),
                        ) if !addr_taken.get(*var).copied().unwrap_or(true) => {
                            cmp_env.insert(
                                lid,
                                CmpInfo {
                                    var: *var,
                                    op: *op,
                                    val: *val,
                                    is_unsigned: ty.is_unsigned(),
                                },
                            );
                        }
                        (
                            Operand::ConstInt(val, ty),
                            Operand::Copy(Place::Local(var)) | Operand::Move(var),
                        ) if !addr_taken.get(*var).copied().unwrap_or(true) => {
                            cmp_env.insert(
                                lid,
                                CmpInfo {
                                    var: *var,
                                    op: flip_cmp(*op),
                                    val: *val,
                                    is_unsigned: ty.is_unsigned(),
                                },
                            );
                        }
                        _ => {}
                    }
                    state[lid] = RangeFact::unknown(is_unsigned);
                }
                _ => {
                    state[lid] = RangeFact::unknown(is_unsigned);
                }
            }
        }
        MirStmt::Call { dest: Some(d), .. } | MirStmt::CallIndirect { dest: Some(d), .. } => {
            let d = *d;
            cmp_env.remove(&d);
            cmp_env.retain(|_, info| info.var != d);
            let is_unsigned = locals.get(d).map(|l| l.ty.is_unsigned()).unwrap_or(false);
            state[d] = RangeFact::unknown(is_unsigned);
        }
        _ => {}
    }
}

fn bounds_check_provably_safe(index: &Operand, len: usize, state: &[RangeFact]) -> bool {
    match index {
        Operand::ConstInt(v, ty) => {
            if ty.is_unsigned() {
                (*v as u64) < (len as u64)
            } else {
                *v >= 0 && (*v as u64) < (len as u64)
            }
        }
        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
            if let Some(fact) = state.get(*lid) {
                fact.nonneg && fact.upper_excl.is_some_and(|u| u <= len as u64)
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Sound MIR range-check elimination pass.
/// Removes `MirStmt::BoundsCheck` statements only when `0 <= index < len` holds
/// on every execution path reaching the check (constant in-bounds indices and
/// provably bounded loop induction variables / guarded locals).
fn eliminate_bounds_checks(func: &mut MirFunction, addr_taken: &[bool]) -> bool {
    if func.blocks.is_empty() {
        return false;
    }
    let has_any_check = func.blocks.iter().any(|bb| {
        bb.stmts
            .iter()
            .any(|s| matches!(s, MirStmt::BoundsCheck { .. }))
    });
    if !has_any_check {
        return false;
    }

    let num_blocks = func.blocks.len();
    let dom = crate::dom::DomTree::from_mir(func);
    let initial_state: Vec<RangeFact> = func
        .locals
        .iter()
        .map(|l| RangeFact::unknown(l.ty.is_unsigned()))
        .collect();

    let mut block_in: Vec<Option<Vec<RangeFact>>> = vec![None; num_blocks];
    block_in[0] = Some(initial_state);
    // Per-target map of incoming predecessor states so forward-edge refinements
    // replace stale predecessor values without false widening.
    let mut pred_facts: Vec<HashMap<BlockId, Vec<RangeFact>>> = vec![HashMap::new(); num_blocks];

    let merge_into = |block_in: &mut Vec<Option<Vec<RangeFact>>>,
                      pred_facts: &mut Vec<HashMap<BlockId, Vec<RangeFact>>>,
                      from_bb: BlockId,
                      target: BlockId,
                      incoming: &[RangeFact]|
     -> bool {
        if target >= block_in.len() {
            return false;
        }
        let is_back_edge = match (dom.rpo_index[target], dom.rpo_index[from_bb]) {
            (Some(target_rpo), Some(from_rpo)) => target_rpo <= from_rpo,
            _ => false,
        };
        if is_back_edge {
            match &mut block_in[target] {
                None => {
                    pred_facts[target].insert(from_bb, incoming.to_vec());
                    block_in[target] = Some(incoming.to_vec());
                    true
                }
                Some(existing) => {
                    let mut diff = false;
                    let mut widened = Vec::with_capacity(existing.len());
                    for (&e, &inc) in existing.iter().zip(incoming.iter()) {
                        let merged = RangeFact::meet_widen(e, inc);
                        if merged != e {
                            diff = true;
                        }
                        widened.push(merged);
                    }
                    pred_facts[target].insert(from_bb, widened.clone());
                    if diff {
                        *existing = widened;
                    }
                    diff
                }
            }
        } else {
            pred_facts[target].insert(from_bb, incoming.to_vec());
            let mut iter = pred_facts[target].values();
            let mut joined = iter.next().cloned().unwrap_or_default();
            for st in iter {
                for (j, &inc) in joined.iter_mut().zip(st.iter()) {
                    *j = RangeFact::join(*j, inc);
                }
            }
            if block_in[target].as_ref() != Some(&joined) {
                block_in[target] = Some(joined);
                true
            } else {
                false
            }
        }
    };

    // Fixed-point forward dataflow analysis
    let mut converged = false;
    for _ in 0..32 {
        let mut any_change = false;
        for &bb_idx in &dom.rpo {
            let Some(mut state) = block_in[bb_idx].clone() else {
                continue;
            };
            let mut cmp_env: HashMap<LocalId, CmpInfo> = HashMap::new();
            for stmt in &func.blocks[bb_idx].stmts {
                step_range_stmt(stmt, &mut state, &mut cmp_env, &func.locals, addr_taken);
            }
            match &func.blocks[bb_idx].terminator {
                Terminator::Goto(target) => {
                    if merge_into(&mut block_in, &mut pred_facts, bb_idx, *target, &state) {
                        any_change = true;
                    }
                }
                Terminator::Branch {
                    cond,
                    then_bb,
                    else_bb,
                } => {
                    let mut then_state = state.clone();
                    let mut else_state = state;
                    if let Operand::Copy(Place::Local(clid)) | Operand::Move(clid) = cond {
                        if let Some(info) = cmp_env.get(clid) {
                            refine_fact(&mut then_state[info.var], info.op, info.val, info.is_unsigned);
                            refine_fact(
                                &mut else_state[info.var],
                                negate_cmp(info.op),
                                info.val,
                                info.is_unsigned,
                            );
                        }
                    }
                    if merge_into(&mut block_in, &mut pred_facts, bb_idx, *then_bb, &then_state) {
                        any_change = true;
                    }
                    if merge_into(&mut block_in, &mut pred_facts, bb_idx, *else_bb, &else_state) {
                        any_change = true;
                    }
                }
                Terminator::Return(_) | Terminator::Unreachable | Terminator::Trap => {}
            }
        }
        if !any_change {
            converged = true;
            break;
        }
    }

    if !converged {
        return false;
    }

    // Eliminate provably safe BoundsCheck statements
    let mut changed = false;
    for &bb_idx in &dom.rpo {
        let Some(mut state) = block_in[bb_idx].clone() else {
            continue;
        };
        let mut cmp_env: HashMap<LocalId, CmpInfo> = HashMap::new();
        let before = func.blocks[bb_idx].stmts.len();
        let mut new_stmts = Vec::with_capacity(before);
        let old_stmts = std::mem::take(&mut func.blocks[bb_idx].stmts);
        for stmt in old_stmts {
            if let MirStmt::BoundsCheck { ref index, len } = stmt {
                if bounds_check_provably_safe(index, len, &state) {
                    continue;
                }
            }
            step_range_stmt(&stmt, &mut state, &mut cmp_env, &func.locals, addr_taken);
            new_stmts.push(stmt);
        }
        if new_stmts.len() != before {
            changed = true;
        }
        func.blocks[bb_idx].stmts = new_stmts;
    }

    changed
}

fn simplify_cfg(func: &mut MirFunction) -> bool {
    let mut changed = false;

    // 1. Fold constant branches & degenerate branches
    for bb in &mut func.blocks {
        match bb.terminator {
            Terminator::Branch {
                cond: Operand::ConstBool(b),
                then_bb,
                else_bb,
            } => {
                bb.terminator = Terminator::Goto(if b { then_bb } else { else_bb });
                changed = true;
            }
            Terminator::Branch {
                then_bb, else_bb, ..
            } if then_bb == else_bb => {
                bb.terminator = Terminator::Goto(then_bb);
                changed = true;
            }
            _ => {}
        }
    }

    // 2. Jump threading through empty Goto-only blocks
    let jump_target: Vec<Option<BlockId>> = func
        .blocks
        .iter()
        .map(|bb| {
            if bb.stmts.is_empty() && !bb.is_loop_header {
                if let Terminator::Goto(t) = bb.terminator {
                    if t != bb.id {
                        return Some(t);
                    }
                }
            }
            None
        })
        .collect();

    let resolve_target = |mut t: BlockId| -> BlockId {
        for _ in 0..8 {
            if let Some(next) = jump_target.get(t).copied().flatten() {
                t = next;
            } else {
                break;
            }
        }
        t
    };

    for bb in &mut func.blocks {
        match &mut bb.terminator {
            Terminator::Goto(t) => {
                let nt = resolve_target(*t);
                if nt != *t {
                    *t = nt;
                    changed = true;
                }
            }
            Terminator::Branch {
                then_bb, else_bb, ..
            } => {
                let nt = resolve_target(*then_bb);
                let ne = resolve_target(*else_bb);
                if nt != *then_bb || ne != *else_bb {
                    *then_bb = nt;
                    *else_bb = ne;
                    changed = true;
                }
            }
            _ => {}
        }
    }

    changed
}

fn is_inlineable_callee(func: &MirFunction, max_blocks: usize, max_stmts: usize) -> bool {
    if matches!(
        func.name.as_str(),
        "main"
            | "wrapping_add_u64"
            | "wrapping_sub_u64"
            | "wrapping_mul_u64"
            | "wrapping_add"
            | "wrapping_sub"
            | "wrapping_mul"
            | "hash_map_ctz16"
    ) {
        return false;
    }
    if func.blocks.is_empty() || func.blocks.len() > max_blocks {
        return false;
    }
    let total_stmts: usize = func.blocks.iter().map(|b| b.stmts.len()).sum();
    if func.multiversion.is_some() {
        return false;
    }
    if total_stmts > max_stmts {
        return false;
    }
    if !is_scalar_type(&func.return_type) {
        return false;
    }
    for l in &func.locals {
        if !is_scalar_type(&l.ty) {
            return false;
        }
    }
    for bb in &func.blocks {
        if bb.is_loop_header {
            return false;
        }
        for stmt in &bb.stmts {
            match stmt {
                // Reject self-recursion, direct/indirect calls, drops, and SIMD stores so
                // inlining stays strictly bounded and never silently drops statements.
                MirStmt::Drop { .. }
                | MirStmt::SimdStore { .. }
                | MirStmt::CallIndirect { .. }
                | MirStmt::Call { .. } => return false,
                MirStmt::Assign(
                    _,
                    Rvalue::Ref { .. } | Rvalue::BoxNew { .. } | Rvalue::SimdOp(_),
                ) => return false,
                MirStmt::Assign(_, _) | MirStmt::BoundsCheck { .. } => {}
            }
        }
    }
    true
}

fn remap_place(place: &Place, base: usize) -> Place {
    match place {
        Place::Local(l) => Place::Local(l + base),
        Place::Static(s) => Place::Static(s.clone()),
        Place::Deref(l) => Place::Deref(l + base),
        Place::Field {
            base: b,
            struct_name,
            field,
            through_ptr,
        } => Place::Field {
            base: Box::new(remap_place(b, base)),
            struct_name: struct_name.clone(),
            field: field.clone(),
            through_ptr: *through_ptr,
        },
        Place::Index {
            base: b,
            index,
            through_ptr,
            array_len,
        } => Place::Index {
            base: Box::new(remap_place(b, base)),
            index: Box::new(remap_operand(index, base)),
            through_ptr: *through_ptr,
            array_len: *array_len,
        },
    }
}

fn remap_operand(op: &Operand, base: usize) -> Operand {
    match op {
        Operand::ConstInt(v, ty) => Operand::ConstInt(*v, ty.clone()),
        Operand::ConstFloat(f, ty) => Operand::ConstFloat(*f, ty.clone()),
        Operand::ConstBool(b) => Operand::ConstBool(*b),
        Operand::ConstStr(s) => Operand::ConstStr(s.clone()),
        Operand::ConstCStr(s) => Operand::ConstCStr(s.clone()),
        Operand::FnAddr(name) => Operand::FnAddr(name.clone()),
        Operand::Unit => Operand::Unit,
        Operand::Copy(p) => Operand::Copy(remap_place(p, base)),
        Operand::Move(l) => Operand::Move(l + base),
    }
}

fn remap_rvalue(rval: &Rvalue, base: usize) -> Rvalue {
    match rval {
        Rvalue::Use(op) => Rvalue::Use(remap_operand(op, base)),
        Rvalue::Unary(u, op) => Rvalue::Unary(*u, remap_operand(op, base)),
        Rvalue::Binary(b, l, r) => Rvalue::Binary(*b, remap_operand(l, base), remap_operand(r, base)),
        Rvalue::Ref { mutable, place } => Rvalue::Ref {
            mutable: *mutable,
            place: remap_place(place, base),
        },
        Rvalue::Cast(op, ty) => Rvalue::Cast(remap_operand(op, base), ty.clone()),
        Rvalue::BoxNew { value, inner_ty } => Rvalue::BoxNew {
            value: remap_operand(value, base),
            inner_ty: inner_ty.clone(),
        },
        Rvalue::StructInit { name, fields } => Rvalue::StructInit {
            name: name.clone(),
            fields: fields
                .iter()
                .map(|(k, v)| (k.clone(), remap_operand(v, base)))
                .collect(),
        },
        Rvalue::ArrayInit { elems, elem_ty } => Rvalue::ArrayInit {
            elems: elems.iter().map(|e| remap_operand(e, base)).collect(),
            elem_ty: elem_ty.clone(),
        },
        Rvalue::ArrayRepeat {
            value,
            len,
            elem_ty,
        } => Rvalue::ArrayRepeat {
            value: remap_operand(value, base),
            len: *len,
            elem_ty: elem_ty.clone(),
        },
        Rvalue::SimdOp(sop) => Rvalue::SimdOp(Box::new(remap_simd_op(sop, base))),
    }
}

fn subst_simd_op(
    sop: &mut SimdOp,
    env: &HashMap<LocalId, Operand>,
    locals: &[LocalDecl],
) -> bool {
    let mut changed = false;
    match sop {
        SimdOp::Splat { value, .. } => changed |= subst_operand(value, env, locals),
        SimdOp::FromArray { array, .. } => changed |= subst_operand(array, env, locals),
        SimdOp::ToArray { vector, .. } => changed |= subst_operand(vector, env, locals),
        SimdOp::Extract { vector, lane, .. } => {
            changed |= subst_operand(vector, env, locals);
            changed |= subst_operand(lane, env, locals);
        }
        SimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            changed |= subst_operand(vector, env, locals);
            changed |= subst_operand(lane, env, locals);
            changed |= subst_operand(value, env, locals);
        }
        SimdOp::Fma { a, b, c, .. } => {
            changed |= subst_operand(a, env, locals);
            changed |= subst_operand(b, env, locals);
            changed |= subst_operand(c, env, locals);
        }
        SimdOp::Cmp { lhs, rhs, .. } => {
            changed |= subst_operand(lhs, env, locals);
            changed |= subst_operand(rhs, env, locals);
        }
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            changed |= subst_operand(mask, env, locals);
            changed |= subst_operand(on_true, env, locals);
            changed |= subst_operand(on_false, env, locals);
        }
        SimdOp::MaskAny { mask, .. }
        | SimdOp::MaskAll { mask, .. }
        | SimdOp::MaskBitmask { mask, .. } => {
            changed |= subst_operand(mask, env, locals);
        }
        SimdOp::Reduce { vector, .. } => {
            changed |= subst_operand(vector, env, locals);
        }
        SimdOp::Shuffle { a, b, .. } => {
            changed |= subst_operand(a, env, locals);
            changed |= subst_operand(b, env, locals);
        }
        SimdOp::Load {
            base_ptr, offset, ..
        } => {
            changed |= subst_operand(base_ptr, env, locals);
            changed |= subst_operand(offset, env, locals);
        }
        SimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            changed |= subst_operand(base_ptr, env, locals);
            changed |= subst_operand(offset, env, locals);
            changed |= subst_operand(mask, env, locals);
            changed |= subst_operand(default, env, locals);
        }
        SimdOp::CpuFeature(_) => {}
    }
    changed
}

fn visit_simd_op_reads(sop: &SimdOp, reads: &mut [usize]) {
    match sop {
        SimdOp::Splat { value, .. } => visit_operand_reads(value, reads),
        SimdOp::FromArray { array, .. } => visit_operand_reads(array, reads),
        SimdOp::ToArray { vector, .. } => visit_operand_reads(vector, reads),
        SimdOp::Extract { vector, lane, .. } => {
            visit_operand_reads(vector, reads);
            visit_operand_reads(lane, reads);
        }
        SimdOp::Insert {
            vector,
            lane,
            value,
            ..
        } => {
            visit_operand_reads(vector, reads);
            visit_operand_reads(lane, reads);
            visit_operand_reads(value, reads);
        }
        SimdOp::Fma { a, b, c, .. } => {
            visit_operand_reads(a, reads);
            visit_operand_reads(b, reads);
            visit_operand_reads(c, reads);
        }
        SimdOp::Cmp { lhs, rhs, .. } => {
            visit_operand_reads(lhs, reads);
            visit_operand_reads(rhs, reads);
        }
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            ..
        } => {
            visit_operand_reads(mask, reads);
            visit_operand_reads(on_true, reads);
            visit_operand_reads(on_false, reads);
        }
        SimdOp::MaskAny { mask, .. }
        | SimdOp::MaskAll { mask, .. }
        | SimdOp::MaskBitmask { mask, .. } => visit_operand_reads(mask, reads),
        SimdOp::Reduce { vector, .. } => visit_operand_reads(vector, reads),
        SimdOp::Shuffle { a, b, .. } => {
            visit_operand_reads(a, reads);
            visit_operand_reads(b, reads);
        }
        SimdOp::Load {
            base_ptr, offset, ..
        } => {
            visit_operand_reads(base_ptr, reads);
            visit_operand_reads(offset, reads);
        }
        SimdOp::MaskedLoad {
            base_ptr,
            offset,
            mask,
            default,
            ..
        } => {
            visit_operand_reads(base_ptr, reads);
            visit_operand_reads(offset, reads);
            visit_operand_reads(mask, reads);
            visit_operand_reads(default, reads);
        }
        SimdOp::CpuFeature(_) => {}
    }
}

fn remap_simd_op(sop: &SimdOp, base: usize) -> SimdOp {
    match sop {
        SimdOp::Splat { value, vec_ty } => SimdOp::Splat {
            value: remap_operand(value, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::FromArray { array, vec_ty } => SimdOp::FromArray {
            array: remap_operand(array, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::ToArray { vector, vec_ty } => SimdOp::ToArray {
            vector: remap_operand(vector, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Extract {
            vector,
            lane,
            vec_ty,
        } => SimdOp::Extract {
            vector: remap_operand(vector, base),
            lane: remap_operand(lane, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Insert {
            vector,
            lane,
            value,
            vec_ty,
        } => SimdOp::Insert {
            vector: remap_operand(vector, base),
            lane: remap_operand(lane, base),
            value: remap_operand(value, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Fma { a, b, c, vec_ty } => SimdOp::Fma {
            a: remap_operand(a, base),
            b: remap_operand(b, base),
            c: remap_operand(c, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Cmp {
            op,
            lhs,
            rhs,
            vec_ty,
        } => SimdOp::Cmp {
            op: *op,
            lhs: remap_operand(lhs, base),
            rhs: remap_operand(rhs, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Select {
            mask,
            on_true,
            on_false,
            vec_ty,
        } => SimdOp::Select {
            mask: remap_operand(mask, base),
            on_true: remap_operand(on_true, base),
            on_false: remap_operand(on_false, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::MaskAny { mask, lanes } => SimdOp::MaskAny {
            mask: remap_operand(mask, base),
            lanes: *lanes,
        },
        SimdOp::MaskAll { mask, lanes } => SimdOp::MaskAll {
            mask: remap_operand(mask, base),
            lanes: *lanes,
        },
        SimdOp::MaskBitmask { mask, lanes } => SimdOp::MaskBitmask {
            mask: remap_operand(mask, base),
            lanes: *lanes,
        },
        SimdOp::Reduce { op, vector, vec_ty } => SimdOp::Reduce {
            op: *op,
            vector: remap_operand(vector, base),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Shuffle {
            a,
            b,
            indices,
            vec_ty,
        } => SimdOp::Shuffle {
            a: remap_operand(a, base),
            b: remap_operand(b, base),
            indices: indices.clone(),
            vec_ty: vec_ty.clone(),
        },
        SimdOp::Load {
            base_ptr,
            offset,
            arr_len,
            vec_ty,
        } => SimdOp::Load {
            base_ptr: remap_operand(base_ptr, base),
            offset: remap_operand(offset, base),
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
        } => SimdOp::MaskedLoad {
            base_ptr: remap_operand(base_ptr, base),
            offset: remap_operand(offset, base),
            mask: remap_operand(mask, base),
            default: remap_operand(default, base),
            arr_len: *arr_len,
            vec_ty: vec_ty.clone(),
        },
        SimdOp::CpuFeature(f) => SimdOp::CpuFeature(f.clone()),
    }
}

fn remap_terminator(term: &Terminator, local_base: usize, block_base: usize) -> Terminator {
    match term {
        Terminator::Goto(t) => Terminator::Goto(t + block_base),
        Terminator::Branch {
            cond,
            then_bb,
            else_bb,
        } => Terminator::Branch {
            cond: remap_operand(cond, local_base),
            then_bb: then_bb + block_base,
            else_bb: else_bb + block_base,
        },
        Terminator::Return(opt) => Terminator::Return(opt.as_ref().map(|o| remap_operand(o, local_base))),
        Terminator::Unreachable => Terminator::Unreachable,
        Terminator::Trap => Terminator::Trap,
    }
}

fn remap_inlineable_stmt(stmt: &MirStmt, local_base: usize) -> MirStmt {
    match stmt {
        MirStmt::Assign(p, r) => {
            MirStmt::Assign(remap_place(p, local_base), remap_rvalue(r, local_base))
        }
        MirStmt::BoundsCheck { index, len } => MirStmt::BoundsCheck {
            index: remap_operand(index, local_base),
            len: *len,
        },
        MirStmt::Call { .. }
        | MirStmt::CallIndirect { .. }
        | MirStmt::SimdStore { .. }
        | MirStmt::Drop { .. } => {
            unreachable!(
                "unexpected non-inlineable statement in inline_small_functions: {:?}",
                stmt
            )
        }
    }
}

fn inline_small_functions(mir: &mut MirProgram, max_blocks: usize, max_stmts: usize) -> Vec<usize> {
    let inlineable_meta: HashMap<&str, (usize, usize)> = mir
        .functions
        .iter()
        .enumerate()
        .filter(|(_, f)| is_inlineable_callee(f, max_blocks, max_stmts))
        .map(|(idx, f)| (f.name.as_str(), (idx, f.params.len())))
        .collect();

    if inlineable_meta.is_empty() {
        return Vec::new();
    }

    // Only clone inlineable callees that are actually called by an eligible caller (<= 256 stmts).
    let mut needed_callee_indices: HashSet<usize> = HashSet::new();
    for func in &mir.functions {
        let total_stmts: usize = func.blocks.iter().map(|b| b.stmts.len()).sum();
        if total_stmts > 256 {
            continue;
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, args, .. } = stmt {
                    if callee != &func.name {
                        if let Some(&(cidx, plen)) = inlineable_meta.get(callee.as_str()) {
                            if plen == args.len() {
                                needed_callee_indices.insert(cidx);
                            }
                        }
                    }
                }
            }
        }
    }

    if needed_callee_indices.is_empty() {
        return Vec::new();
    }

    let callees: HashMap<String, MirFunction> = needed_callee_indices
        .into_iter()
        .map(|idx| {
            let f = &mir.functions[idx];
            (f.name.clone(), f.clone())
        })
        .collect();

    let mut dirty_funcs = Vec::new();

    for (func_idx, func) in mir.functions.iter_mut().enumerate() {
        // Avoid blowing up huge generated throughput files
        let mut total_stmts: usize = func.blocks.iter().map(|b| b.stmts.len()).sum();
        if total_stmts > 256 {
            continue;
        }
        let fn_name = func.name.clone();
        let mut func_inlined = false;

        let mut bb_idx = 0;
        while bb_idx < func.blocks.len() && total_stmts <= 256 {
            let call_pos = func.blocks[bb_idx].stmts.iter().position(|stmt| {
                if let MirStmt::Call { callee, args, .. } = stmt {
                    callee != &fn_name
                        && callees
                            .get(callee)
                            .map(|cf| cf.params.len() == args.len())
                            .unwrap_or(false)
                } else {
                    false
                }
            });

            let Some(pos) = call_pos else {
                bb_idx += 1;
                continue;
            };

            let (dest, callee_name, args) = match func.blocks[bb_idx].stmts[pos].clone() {
                MirStmt::Call { dest, callee, args } => (dest, callee, args),
                _ => unreachable!(),
            };
            let cf = &callees[&callee_name];
            let local_base = func.locals.len();
            for l in &cf.locals {
                func.locals.push(LocalDecl {
                    id: l.id + local_base,
                    name: format!("_inl_{}_{}", callee_name, l.name),
                    ty: l.ty.clone(),
                    alias: l.alias,
                });
            }

            if cf.blocks.len() == 1 && matches!(cf.blocks[0].terminator, Terminator::Return(_)) {
                // Fast single-block inline: splice directly into bb_idx
                let mut replacement = Vec::with_capacity(cf.params.len() + cf.blocks[0].stmts.len() + 1);
                for (&pid, arg) in cf.params.iter().zip(args.iter()) {
                    replacement.push(MirStmt::Assign(
                        Place::Local(pid + local_base),
                        Rvalue::Use(arg.clone()),
                    ));
                }
                for cstmt in &cf.blocks[0].stmts {
                    replacement.push(remap_inlineable_stmt(cstmt, local_base));
                }
                if let (Some(d), Terminator::Return(Some(ret_op))) =
                    (dest, &cf.blocks[0].terminator)
                {
                    replacement.push(MirStmt::Assign(
                        Place::Local(d),
                        Rvalue::Use(remap_operand(ret_op, local_base)),
                    ));
                }
                total_stmts += replacement.len();
                func.blocks[bb_idx].stmts.splice(pos..=pos, replacement);
            } else {
                // Multi-block inline: split bb_idx at `pos`, splice cloned callee CFG, continue at `cont_bb`
                let after_stmts = func.blocks[bb_idx].stmts.split_off(pos + 1);
                func.blocks[bb_idx].stmts.pop(); // remove the Call stmt
                let old_term = std::mem::replace(&mut func.blocks[bb_idx].terminator, Terminator::Unreachable);
                let old_latch = func.blocks[bb_idx].loop_latch_target.take();

                // Append param assignments to current block
                for (&pid, arg) in cf.params.iter().zip(args.iter()) {
                    func.blocks[bb_idx].stmts.push(MirStmt::Assign(
                        Place::Local(pid + local_base),
                        Rvalue::Use(arg.clone()),
                    ));
                }

                let block_base = func.blocks.len();
                let cont_bb_id = block_base + cf.blocks.len();
                func.blocks[bb_idx].terminator = Terminator::Goto(block_base);

                // Clone callee blocks, turning Return into Assign(dest) + Goto(cont_bb_id)
                for cbb in &cf.blocks {
                    let mut stmts = Vec::with_capacity(cbb.stmts.len() + 1);
                    for cstmt in &cbb.stmts {
                        stmts.push(remap_inlineable_stmt(cstmt, local_base));
                    }
                    let term = match &cbb.terminator {
                        Terminator::Return(ret_opt) => {
                            if let (Some(d), Some(ret_op)) = (dest, ret_opt) {
                                stmts.push(MirStmt::Assign(
                                    Place::Local(d),
                                    Rvalue::Use(remap_operand(ret_op, local_base)),
                                ));
                            }
                            Terminator::Goto(cont_bb_id)
                        }
                        other => remap_terminator(other, local_base, block_base),
                    };
                    total_stmts += stmts.len();
                    func.blocks.push(BasicBlock {
                        id: cbb.id + block_base,
                        stmts,
                        terminator: term,
                        is_loop_header: false,
                        loop_latch_target: None,
                    });
                }

                // Append continuation block with remaining statements & original terminator
                func.blocks.push(BasicBlock {
                    id: cont_bb_id,
                    stmts: after_stmts,
                    terminator: old_term,
                    is_loop_header: false,
                    loop_latch_target: old_latch,
                });
            }

            func_inlined = true;
        }

        if func_inlined {
            dirty_funcs.push(func_idx);
        }
    }

    dirty_funcs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AliasMeta;

    fn mk_local(id: LocalId, name: &str, ty: Type) -> LocalDecl {
        LocalDecl {
            id,
            name: name.to_string(),
            ty,
            alias: AliasMeta::default(),
        }
    }

    fn mk_program(functions: Vec<MirFunction>) -> MirProgram {
        MirProgram {
            structs: Vec::new(),
            layouts: HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions,
        }
    }

    fn mk_simple_fn(
        name: &str,
        params: Vec<LocalId>,
        return_type: Type,
        locals: Vec<LocalDecl>,
        blocks: Vec<BasicBlock>,
    ) -> MirFunction {
        MirFunction {
            name: name.to_string(),
            params,
            return_type,
            multiversion: None,
            fast_math: false,
            locals,
            blocks,
        }
    }

    fn fold_bin(op: BinaryOp, a: i64, b: i64, ty: Type, overflow_checks: bool) -> (bool, Rvalue) {
        let mut rval = Rvalue::Binary(
            op,
            Operand::ConstInt(a, ty.clone()),
            Operand::ConstInt(b, ty),
        );
        let changed = fold_and_simplify_rvalue(&mut rval, &[], overflow_checks);
        (changed, rval)
    }

    fn fold_neg(v: i64, ty: Type, overflow_checks: bool) -> (bool, Rvalue) {
        let mut rval = Rvalue::Unary(UnaryOp::Neg, Operand::ConstInt(v, ty));
        let changed = fold_and_simplify_rvalue(&mut rval, &[], overflow_checks);
        (changed, rval)
    }

    #[test]
    fn wrapping_add_sub_mul_all_eight_widths() {
        // I8
        assert!(matches!(
            fold_bin(BinaryOp::Add, 127, 1, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(-128, Type::I8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, -128, 1, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(127, Type::I8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 16, 16, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::I8)))
        ));

        // U8: 200u8 + 100u8 wraps to 44u8 (never 300)
        assert!(matches!(
            fold_bin(BinaryOp::Add, 200, 100, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(44, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, 0, 1, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(255, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 20, 20, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(144, Type::U8)))
        ));

        // I16
        assert!(matches!(
            fold_bin(BinaryOp::Add, i16::MAX as i64, 1, Type::I16, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I16))) if v == i16::MIN as i64
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, i16::MIN as i64, 1, Type::I16, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I16))) if v == i16::MAX as i64
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 256, 128, Type::I16, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I16))) if v == i16::MIN as i64
        ));

        // U16
        assert!(matches!(
            fold_bin(BinaryOp::Add, u16::MAX as i64, 1, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::U16)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, 0, 1, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(65535, Type::U16)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 256, 257, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(256, Type::U16)))
        ));

        // I32
        assert!(matches!(
            fold_bin(BinaryOp::Add, i32::MAX as i64, 1, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I32))) if v == i32::MIN as i64
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, i32::MIN as i64, 1, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I32))) if v == i32::MAX as i64
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 65536, 65536, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::I32)))
        ));

        // U32
        assert!(matches!(
            fold_bin(BinaryOp::Add, u32::MAX as i64, 1, Type::U32, false),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::U32)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, 0, 1, Type::U32, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::U32))) if v == u32::MAX as i64
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 65536, 65537, Type::U32, false),
            (true, Rvalue::Use(Operand::ConstInt(65536, Type::U32)))
        ));

        // I64
        assert!(matches!(
            fold_bin(BinaryOp::Add, i64::MAX, 1, Type::I64, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I64))) if v == i64::MIN
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, i64::MIN, 1, Type::I64, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I64))) if v == i64::MAX
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 1 << 32, 1 << 32, Type::I64, false),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::I64)))
        ));

        // U64
        assert!(matches!(
            fold_bin(BinaryOp::Add, u64::MAX as i64, 1, Type::U64, false),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::U64)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, 0, 1, Type::U64, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::U64))) if v == u64::MAX as i64
        ));
    }

    #[test]
    fn overflow_checks_preserve_overflowing_ops_and_fold_safe_ops() {
        // Overflowing narrow and 64-bit arithmetic stays unfolded
        for (op, a, b, ty) in [
            (BinaryOp::Add, 127, 1, Type::I8),
            (BinaryOp::Add, 200, 100, Type::U8),
            (BinaryOp::Sub, 0, 1, Type::U8),
            (BinaryOp::Add, i16::MAX as i64, 1, Type::I16),
            (BinaryOp::Add, u16::MAX as i64, 1, Type::U16),
            (BinaryOp::Add, i32::MAX as i64, 1, Type::I32),
            (BinaryOp::Sub, 0, 1, Type::U32),
            (BinaryOp::Mul, 100_000, 100_000, Type::I32),
            (BinaryOp::Add, i64::MAX, 1, Type::I64),
            (BinaryOp::Sub, 0, 1, Type::U64),
        ] {
            let (changed, rval) = fold_bin(op, a, b, ty.clone(), true);
            assert!(!changed, "expected overflowing {:?} on {:?} to remain unfolded", op, ty);
            assert!(matches!(rval, Rvalue::Binary(..)));
        }

        // Non-overflowing arithmetic still folds with overflow_checks = true
        assert!(matches!(
            fold_bin(BinaryOp::Add, 100, 50, Type::U8, true),
            (true, Rvalue::Use(Operand::ConstInt(150, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Sub, 10, 3, Type::I16, true),
            (true, Rvalue::Use(Operand::ConstInt(7, Type::I16)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Mul, 7, 6, Type::I32, true),
            (true, Rvalue::Use(Operand::ConstInt(42, Type::I32)))
        ));
    }

    #[test]
    fn negation_wrapping_and_checked_all_widths() {
        // Unchecked negation wraps signed minimums to themselves and unsigned to 2^W - v
        assert!(matches!(
            fold_neg(i8::MIN as i64, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I8))) if v == i8::MIN as i64
        ));
        assert!(matches!(
            fold_neg(i16::MIN as i64, Type::I16, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I16))) if v == i16::MIN as i64
        ));
        assert!(matches!(
            fold_neg(i32::MIN as i64, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I32))) if v == i32::MIN as i64
        ));
        assert!(matches!(
            fold_neg(i64::MIN, Type::I64, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I64))) if v == i64::MIN
        ));
        assert!(matches!(
            fold_neg(1, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(255, Type::U8)))
        ));
        assert!(matches!(
            fold_neg(1, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(65535, Type::U16)))
        ));
        assert!(matches!(
            fold_neg(1, Type::U32, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::U32))) if v == u32::MAX as i64
        ));
        assert!(matches!(
            fold_neg(1, Type::U64, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::U64))) if v == u64::MAX as i64
        ));

        // Checked negation preserves signed minimums and non-zero unsigned
        for (v, ty) in [
            (i8::MIN as i64, Type::I8),
            (i16::MIN as i64, Type::I16),
            (i32::MIN as i64, Type::I32),
            (i64::MIN, Type::I64),
            (1, Type::U8),
            (1, Type::U16),
            (1, Type::U32),
            (1, Type::U64),
        ] {
            let (changed, _) = fold_neg(v, ty.clone(), true);
            assert!(!changed, "checked neg of {} ({:?}) must stay unfolded", v, ty);
        }

        // Checked negation of safe values folds
        assert!(matches!(
            fold_neg(42, Type::I8, true),
            (true, Rvalue::Use(Operand::ConstInt(-42, Type::I8)))
        ));
        assert!(matches!(
            fold_neg(0, Type::U8, true),
            (true, Rvalue::Use(Operand::ConstInt(0, Type::U8)))
        ));
    }

    #[test]
    fn div_and_rem_guard_type_min_and_zero_extend_unsigned() {
        // Signed MIN / -1 and MIN % -1 must stay unfolded for all signed widths in both modes
        for (min_val, ty) in [
            (i8::MIN as i64, Type::I8),
            (i16::MIN as i64, Type::I16),
            (i32::MIN as i64, Type::I32),
            (i64::MIN, Type::I64),
        ] {
            for overflow_checks in [false, true] {
                let (c_div, _) = fold_bin(BinaryOp::Div, min_val, -1, ty.clone(), overflow_checks);
                let (c_rem, _) = fold_bin(BinaryOp::Rem, min_val, -1, ty.clone(), overflow_checks);
                assert!(!c_div, "MIN / -1 must stay unfolded for {:?}", ty);
                assert!(!c_rem, "MIN % -1 must stay unfolded for {:?}", ty);
            }
        }

        // Division by zero stays unfolded (including narrow-wrapped zero like 256 as u8)
        assert!(!fold_bin(BinaryOp::Div, 10, 0, Type::I32, false).0);
        assert!(!fold_bin(BinaryOp::Div, 10, 256, Type::U8, false).0);
        assert!(!fold_bin(BinaryOp::Rem, 10, 256, Type::U8, false).0);

        // Unsigned operands zero-extend at their type width (e.g. -1i64 as U8 == 255)
        assert!(matches!(
            fold_bin(BinaryOp::Div, -1, 2, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(127, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Rem, -1, 10, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(5, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Div, -1, 2, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(32767, Type::U16)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Div, -1, 2, Type::U32, false),
            (true, Rvalue::Use(Operand::ConstInt(2147483647, Type::U32)))
        ));
        // Signed normal div/rem
        assert!(matches!(
            fold_bin(BinaryOp::Div, -128, 2, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(-64, Type::I8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Rem, -15, 4, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(-3, Type::I32)))
        ));
    }

    #[test]
    fn shifts_mask_by_bit_width_and_normalize() {
        // Shift counts >= bit_width wrap modulo bit_width
        assert!(matches!(
            fold_bin(BinaryOp::Shl, 1, 8, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(1, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shl, 1, 7, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(-128, Type::I8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shl, 1, 16, Type::I16, false),
            (true, Rvalue::Use(Operand::ConstInt(1, Type::I16)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shl, 1, 32, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(1, Type::I32)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shl, 1, 31, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(v, Type::I32))) if v == i32::MIN as i64
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shl, 1, 64, Type::U64, false),
            (true, Rvalue::Use(Operand::ConstInt(1, Type::U64)))
        ));

        // Unsigned Shr zero-extends at type width before shifting
        assert!(matches!(
            fold_bin(BinaryOp::Shr, -1, 1, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(127, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shr, 128, 8, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(128, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shr, -1, 1, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(32767, Type::U16)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shr, -1, 1, Type::U32, false),
            (true, Rvalue::Use(Operand::ConstInt(2147483647, Type::U32)))
        ));

        // Signed Shr sign-extends at type width
        assert!(matches!(
            fold_bin(BinaryOp::Shr, -128, 1, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(-64, Type::I8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Shr, -1, 32, Type::I32, false),
            (true, Rvalue::Use(Operand::ConstInt(-1, Type::I32)))
        ));
    }

    #[test]
    fn comparisons_and_bitwise_normalize_operands() {
        // Unsigned U8: -1i64 normalizes to 255 > 1
        assert!(matches!(
            fold_bin(BinaryOp::Gt, -1, 1, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstBool(true)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Eq, 256, 0, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstBool(true)))
        ));
        // Signed I8: 255 normalizes to -1 < 0
        assert!(matches!(
            fold_bin(BinaryOp::Lt, 255, 0, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstBool(true)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::Ne, 128, -128, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstBool(false)))
        ));
        // Bitwise results stay normalized
        assert!(matches!(
            fold_bin(BinaryOp::BitOr, 0x100, 0x0f, Type::U8, false),
            (true, Rvalue::Use(Operand::ConstInt(0x0f, Type::U8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::BitXor, 0xff, 0x00, Type::I8, false),
            (true, Rvalue::Use(Operand::ConstInt(-1, Type::I8)))
        ));
        assert!(matches!(
            fold_bin(BinaryOp::BitAnd, -1, 0x1234, Type::U16, false),
            (true, Rvalue::Use(Operand::ConstInt(0x1234, Type::U16)))
        ));
    }

    #[test]
    fn opt_level_zero_skips_all_passes() {
        let func = mk_simple_fn(
            "f",
            vec![],
            Type::U8,
            vec![mk_local(0, "x", Type::U8), mk_local(1, "dead", Type::U8)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::ConstInt(200, Type::U8),
                            Operand::ConstInt(100, Type::U8),
                        ),
                    ),
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Use(Operand::ConstInt(7, Type::U8)),
                    ),
                ],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let mut mir = mk_program(vec![func]);
        optimize_mir_with_config(
            &mut mir,
            MirOptConfig {
                opt_level: 0,
                overflow_checks: false,
            },
        );
        let bb = &mir.functions[0].blocks[0];
        assert_eq!(bb.stmts.len(), 2, "opt_level 0 must not eliminate dead stores");
        assert!(
            matches!(bb.stmts[0], MirStmt::Assign(_, Rvalue::Binary(BinaryOp::Add, ..))),
            "opt_level 0 must not fold constants"
        );
    }

    #[test]
    fn passes_copy_prop_coalesce_dse_cfg_and_rce() {
        // Test constant/copy propagation, DSE (respecting overflow_checks), RCE, and CFG simplification
        let func = mk_simple_fn(
            "passes",
            vec![],
            Type::I32,
            vec![
                mk_local(0, "a", Type::I32),
                mk_local(1, "b", Type::I32),
                mk_local(2, "dead", Type::I32),
                mk_local(3, "cond", Type::Bool),
            ],
            vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Use(Operand::ConstInt(2, Type::I32)),
                        ),
                        MirStmt::BoundsCheck {
                            index: Operand::Copy(Place::Local(0)),
                            len: 4,
                        },
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(0)),
                                Operand::ConstInt(3, Type::I32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::ConstInt(i32::MAX as i64, Type::I32),
                                Operand::ConstInt(1, Type::I32),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Use(Operand::ConstBool(true)),
                        ),
                    ],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(3)),
                        then_bb: 1,
                        else_bb: 2,
                    },
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![],
                    terminator: Terminator::Goto(3),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::ConstInt(0, Type::I32))),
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
        );

        // With overflow_checks = false: dead overflowing store is eliminated, RCE removes check,
        // CFG folds branch and threads jump bb0 -> bb3, and return value propagates to 5.
        let mut mir_unchecked = mk_program(vec![func.clone()]);
        optimize_mir_with_config(
            &mut mir_unchecked,
            MirOptConfig {
                opt_level: 2,
                overflow_checks: false,
            },
        );
        let f_un = &mir_unchecked.functions[0];
        assert!(
            !f_un.blocks[0]
                .stmts
                .iter()
                .any(|s| matches!(s, MirStmt::BoundsCheck { .. })),
            "RCE should remove constant in-bounds check"
        );
        assert_eq!(
            f_un.blocks[0].stmts.len(),
            0,
            "SCCP propagates b = 5 across Goto into bb3 and DSE removes all dead stores in bb0"
        );
        assert!(
            matches!(
                f_un.blocks[3].terminator,
                Terminator::Return(Some(Operand::ConstInt(5, Type::I32)))
            ),
            "SCCP should propagate b = 5 across blocks directly into bb3's return"
        );
        assert!(
            matches!(f_un.blocks[0].terminator, Terminator::Goto(3)),
            "CFG should fold constant branch and thread jump to bb3"
        );

        // With overflow_checks = true: dead overflowing Add must be retained so it traps at runtime.
        let mut mir_checked = mk_program(vec![func]);
        optimize_mir_with_config(
            &mut mir_checked,
            MirOptConfig {
                opt_level: 2,
                overflow_checks: true,
            },
        );
        let f_ck = &mir_checked.functions[0];
        assert!(
            f_ck.blocks[0].stmts.iter().any(|s| matches!(
                s,
                MirStmt::Assign(Place::Local(_), Rvalue::Binary(BinaryOp::Add, ..))
            )),
            "DSE must retain potentially trapping arithmetic when overflow_checks is true"
        );
    }

    #[test]
    fn opt_level_1_limits_inlining_compared_to_opt_level_2() {
        // Multi-block helper (2 blocks) + tiny single-block helper + caller
        let tiny_helper = mk_simple_fn(
            "tiny",
            vec![0],
            Type::I32,
            vec![mk_local(0, "x", Type::I32), mk_local(1, "r", Type::I32)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Assign(
                    Place::Local(1),
                    Rvalue::Binary(
                        BinaryOp::Add,
                        Operand::Copy(Place::Local(0)),
                        Operand::ConstInt(1, Type::I32),
                    ),
                )],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let multi_block_helper = mk_simple_fn(
            "multi_block",
            vec![0],
            Type::I32,
            vec![
                mk_local(0, "x", Type::I32),
                mk_local(1, "c", Type::Bool),
            ],
            vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Binary(
                            BinaryOp::Gt,
                            Operand::Copy(Place::Local(0)),
                            Operand::ConstInt(0, Type::I32),
                        ),
                    )],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(1)),
                        then_bb: 1,
                        else_bb: 2,
                    },
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::ConstInt(0, Type::I32))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        );

        let caller = mk_simple_fn(
            "caller",
            vec![0],
            Type::I32,
            vec![
                mk_local(0, "x", Type::I32),
                mk_local(1, "a", Type::I32),
                mk_local(2, "b", Type::I32),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Call {
                        dest: Some(1),
                        callee: "tiny".to_string(),
                        args: vec![Operand::Copy(Place::Local(0))],
                    },
                    MirStmt::Call {
                        dest: Some(2),
                        callee: "multi_block".to_string(),
                        args: vec![Operand::Copy(Place::Local(1))],
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(2)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let base_prog = mk_program(vec![tiny_helper, multi_block_helper, caller]);

        let has_call = |prog: &MirProgram, target: &str| -> bool {
            let caller_fn = prog.functions.iter().find(|f| f.name == "caller").unwrap();
            caller_fn.blocks.iter().any(|bb| {
                bb.stmts
                    .iter()
                    .any(|s| matches!(s, MirStmt::Call { callee, .. } if callee == target))
            })
        };

        // opt_level = 1: inlines tiny single-block helper, keeps multi-block helper as a call
        let mut prog_o1 = base_prog.clone();
        optimize_mir_with_config(
            &mut prog_o1,
            MirOptConfig {
                opt_level: 1,
                overflow_checks: false,
            },
        );
        assert!(!has_call(&prog_o1, "tiny"), "opt_level 1 should inline tiny single-block helper");
        assert!(has_call(&prog_o1, "multi_block"), "opt_level 1 should not inline multi-block helper");

        // opt_level = 2: inlines both tiny and multi-block helpers
        let mut prog_o2 = base_prog;
        optimize_mir_with_config(
            &mut prog_o2,
            MirOptConfig {
                opt_level: 2,
                overflow_checks: false,
            },
        );
        assert!(!has_call(&prog_o2, "tiny"), "opt_level 2 should inline tiny helper");
        assert!(!has_call(&prog_o2, "multi_block"), "opt_level 2 should inline multi-block helper");
    }

    #[test]
    fn inliner_rejects_callee_with_call_indirect() {
        let indirect_helper = mk_simple_fn(
            "indirect_wrapper",
            vec![0],
            Type::I32,
            vec![mk_local(0, "x", Type::I32), mk_local(1, "r", Type::I32)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::CallIndirect {
                    dest: Some(1),
                    callee: Operand::FnAddr("secret".to_string()),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let caller = mk_simple_fn(
            "caller",
            vec![0],
            Type::I32,
            vec![mk_local(0, "x", Type::I32), mk_local(1, "res", Type::I32)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(1),
                    callee: "indirect_wrapper".to_string(),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let base_prog = mk_program(vec![indirect_helper, caller]);

        for opt_level in [1u8, 2u8] {
            let mut prog = base_prog.clone();
            optimize_mir_with_config(
                &mut prog,
                MirOptConfig {
                    opt_level,
                    overflow_checks: false,
                },
            );

            let caller_fn = prog.functions.iter().find(|f| f.name == "caller").unwrap();
            assert!(
                caller_fn.blocks.iter().any(|bb| {
                    bb.stmts.iter().any(|s| {
                        matches!(s, MirStmt::Call { callee, .. } if callee == "indirect_wrapper")
                    })
                }),
                "opt_level {} must not inline helper containing CallIndirect",
                opt_level
            );

            let helper_fn = prog
                .functions
                .iter()
                .find(|f| f.name == "indirect_wrapper")
                .unwrap();
            assert!(
                helper_fn.blocks.iter().any(|bb| {
                    bb.stmts
                        .iter()
                        .any(|s| matches!(s, MirStmt::CallIndirect { .. }))
                }),
                "opt_level {} must preserve CallIndirect inside helper",
                opt_level
            );
        }
    }

    #[test]
    fn inliner_preserves_single_block_trap_and_unreachable_terminators() {
        for (helper_name, term) in [
            ("trap_helper", Terminator::Trap),
            ("unreachable_helper", Terminator::Unreachable),
        ] {
            let helper = mk_simple_fn(
                helper_name,
                vec![0],
                Type::Unit,
                vec![mk_local(0, "x", Type::I32)],
                vec![BasicBlock {
                    id: 0,
                    stmts: vec![],
                    terminator: term.clone(),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            );

            let caller = mk_simple_fn(
                "caller",
                vec![0],
                Type::I32,
                vec![mk_local(0, "x", Type::I32), mk_local(1, "after", Type::I32)],
                vec![BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Call {
                            dest: None,
                            callee: helper_name.to_string(),
                            args: vec![Operand::Copy(Place::Local(0))],
                        },
                        MirStmt::Assign(
                            Place::Local(1),
                            Rvalue::Use(Operand::ConstInt(99, Type::I32)),
                        ),
                    ],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            );

            let base_prog = mk_program(vec![helper, caller]);

            for opt_level in [1u8, 2u8] {
                let mut prog = base_prog.clone();
                optimize_mir_with_config(
                    &mut prog,
                    MirOptConfig {
                        opt_level,
                        overflow_checks: false,
                    },
                );

                let caller_fn = prog.functions.iter().find(|f| f.name == "caller").unwrap();
                assert!(
                    !caller_fn.blocks.iter().any(|bb| {
                        bb.stmts.iter().any(|s| {
                            matches!(s, MirStmt::Call { callee, .. } if callee == helper_name)
                        })
                    }),
                    "opt_level {} should inline single-block {}",
                    opt_level,
                    helper_name
                );

                // Follow reachable blocks from entry block 0: must reach the helper's
                // terminator and never fall through to a Return terminator.
                let mut visited = std::collections::HashSet::new();
                let mut worklist = vec![0usize];
                let mut saw_expected_term = false;
                let mut saw_return = false;
                while let Some(bid) = worklist.pop() {
                    if !visited.insert(bid) {
                        continue;
                    }
                    let bb = caller_fn
                        .blocks
                        .iter()
                        .find(|b| b.id == bid)
                        .expect("reachable block must exist");
                    match &bb.terminator {
                        Terminator::Goto(t) => worklist.push(*t),
                        Terminator::Branch {
                            then_bb, else_bb, ..
                        } => {
                            worklist.push(*then_bb);
                            worklist.push(*else_bb);
                        }
                        Terminator::Return(_) => saw_return = true,
                        Terminator::Trap => {
                            if matches!(term, Terminator::Trap) {
                                saw_expected_term = true;
                            }
                        }
                        Terminator::Unreachable => {
                            if matches!(term, Terminator::Unreachable) {
                                saw_expected_term = true;
                            }
                        }
                    }
                }

                assert!(
                    saw_expected_term,
                    "opt_level {} must preserve {:?} terminator when inlining {}",
                    opt_level,
                    term,
                    helper_name
                );
                assert!(
                    !saw_return,
                    "opt_level {} must not fall through to continuation block after inlining {}",
                    opt_level,
                    helper_name
                );
            }
        }
    }

    #[test]
    fn binary_float_constant_folding_f32_and_f64_ieee754() {
        let fold_f = |op: BinaryOp, a: f64, b: f64, ty: Type| -> (bool, Rvalue) {
            let mut rval = Rvalue::Binary(
                op,
                Operand::ConstFloat(a, ty.clone()),
                Operand::ConstFloat(b, ty),
            );
            let changed = fold_and_simplify_rvalue(&mut rval, &[], false);
            (changed, rval)
        };

        // Finite f64 arithmetic
        assert!(matches!(
            fold_f(BinaryOp::Add, 1.5, 2.25, Type::F64),
            (true, Rvalue::Use(Operand::ConstFloat(v, Type::F64))) if v == 3.75
        ));
        assert!(matches!(
            fold_f(BinaryOp::Sub, 5.5, 2.0, Type::F64),
            (true, Rvalue::Use(Operand::ConstFloat(v, Type::F64))) if v == 3.5
        ));
        assert!(matches!(
            fold_f(BinaryOp::Mul, 3.0, 2.5, Type::F64),
            (true, Rvalue::Use(Operand::ConstFloat(v, Type::F64))) if v == 7.5
        ));
        assert!(matches!(
            fold_f(BinaryOp::Div, 7.5, 2.5, Type::F64),
            (true, Rvalue::Use(Operand::ConstFloat(v, Type::F64))) if v == 3.0
        ));

        // Finite f32 arithmetic preserves f32 rounding
        assert!(matches!(
            fold_f(BinaryOp::Add, 1.5, 2.5, Type::F32),
            (true, Rvalue::Use(Operand::ConstFloat(v, Type::F32))) if v == 4.0
        ));
        let (changed_f32, rval_f32) = fold_f(BinaryOp::Div, 1.0, 3.0, Type::F32);
        assert!(changed_f32);
        match rval_f32 {
            Rvalue::Use(Operand::ConstFloat(v, Type::F32)) => {
                assert_eq!(v, (1.0f32 / 3.0f32) as f64);
            }
            other => panic!("expected ConstFloat F32, got {:?}", other),
        }

        // Non-finite results (div by zero, overflow to Inf, NaN) must stay unfolded
        assert!(!fold_f(BinaryOp::Div, 1.0, 0.0, Type::F64).0);
        assert!(!fold_f(BinaryOp::Div, 0.0, 0.0, Type::F64).0);
        assert!(!fold_f(BinaryOp::Div, 1.0, 0.0, Type::F32).0);
        assert!(!fold_f(BinaryOp::Mul, 1e308, 1e10, Type::F64).0);
        assert!(!fold_f(BinaryOp::Add, f64::NAN, 1.0, Type::F64).0);

        // IEEE-754 float comparisons (including NaN) fold to ConstBool
        assert!(matches!(
            fold_f(BinaryOp::Lt, 1.5, 2.5, Type::F64),
            (true, Rvalue::Use(Operand::ConstBool(true)))
        ));
        assert!(matches!(
            fold_f(BinaryOp::Eq, f64::NAN, f64::NAN, Type::F64),
            (true, Rvalue::Use(Operand::ConstBool(false)))
        ));
        assert!(matches!(
            fold_f(BinaryOp::Ne, f64::NAN, f64::NAN, Type::F64),
            (true, Rvalue::Use(Operand::ConstBool(true)))
        ));
    }

    #[test]
    fn sccp_propagates_constants_into_loop_and_prunes_dead_branch() {
        // bb0: limit = 10; flag = 1; sum = 0; i = 0; goto bb1
        // bb1 (loop): cond = i < limit; branch cond -> bb2, bb5
        // bb2: cmp = flag == 1; branch cmp -> bb3, bb4
        // bb3: t = i + limit; sum = sum + t; i = i + 1; goto bb1
        // bb4 (dead): sum = sum + 9999; i = i + 1; goto bb1
        // bb5: return sum
        let func = mk_simple_fn(
            "loop_prop",
            vec![],
            Type::I64,
            vec![
                mk_local(0, "limit", Type::I64),
                mk_local(1, "flag", Type::I64),
                mk_local(2, "sum", Type::I64),
                mk_local(3, "i", Type::I64),
                mk_local(4, "cond", Type::Bool),
                mk_local(5, "cmp", Type::Bool),
                mk_local(6, "t", Type::I64),
            ],
            vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::ConstInt(10, Type::I64))),
                        MirStmt::Assign(Place::Local(1), Rvalue::Use(Operand::ConstInt(1, Type::I64))),
                        MirStmt::Assign(Place::Local(2), Rvalue::Use(Operand::ConstInt(0, Type::I64))),
                        MirStmt::Assign(Place::Local(3), Rvalue::Use(Operand::ConstInt(0, Type::I64))),
                    ],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(4),
                        Rvalue::Binary(
                            BinaryOp::Lt,
                            Operand::Copy(Place::Local(3)),
                            Operand::Copy(Place::Local(0)),
                        ),
                    )],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(4)),
                        then_bb: 2,
                        else_bb: 5,
                    },
                    is_loop_header: true,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(5),
                        Rvalue::Binary(
                            BinaryOp::Eq,
                            Operand::Copy(Place::Local(1)),
                            Operand::ConstInt(1, Type::I64),
                        ),
                    )],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(5)),
                        then_bb: 3,
                        else_bb: 4,
                    },
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 3,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(3)),
                                Operand::Copy(Place::Local(0)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(2)),
                                Operand::Copy(Place::Local(6)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(3)),
                                Operand::ConstInt(1, Type::I64),
                            ),
                        ),
                    ],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: Some(1),
                },
                BasicBlock {
                    id: 4,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(2)),
                                Operand::ConstInt(9999, Type::I64),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(3)),
                                Operand::ConstInt(1, Type::I64),
                            ),
                        ),
                    ],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: Some(1),
                },
                BasicBlock {
                    id: 5,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(2)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        );

        let mut mir = mk_program(vec![func]);
        optimize_mir(&mut mir);
        let f = &mir.functions[0];

        // Dead else branch bb4 must be pruned to Unreachable with no stmts.
        assert!(f.blocks[4].stmts.is_empty(), "dead branch bb4 should be cleared");
        assert!(
            matches!(f.blocks[4].terminator, Terminator::Unreachable),
            "dead branch bb4 should be Unreachable"
        );
        // Entry constant `limit = 10` should propagate into bb1 (`i < 10`) and bb3 (`i + 10`).
        assert!(
            f.blocks[1].stmts.iter().any(|s| matches!(
                s,
                MirStmt::Assign(_, Rvalue::Binary(BinaryOp::Lt, _, Operand::ConstInt(10, Type::I64)))
            )),
            "limit = 10 should propagate into loop header comparison"
        );
        assert!(
            f.blocks[3].stmts.iter().any(|s| matches!(
                s,
                MirStmt::Assign(_, Rvalue::Binary(BinaryOp::Add, _, Operand::ConstInt(10, Type::I64)))
            )),
            "limit = 10 should propagate into loop body"
        );
    }

    #[test]
    fn gvn_deduplicates_redundant_expressions_and_respects_addr_taken_and_overflow_checks() {
        // Compute x * y + 7 twice (second time commuted as y * x + 7) across a Goto edge.
        let func = mk_simple_fn(
            "gvn_test",
            vec![0, 1],
            Type::I64,
            vec![
                mk_local(0, "x", Type::I64),
                mk_local(1, "y", Type::I64),
                mk_local(2, "m1", Type::I64),
                mk_local(3, "a1", Type::I64),
                mk_local(4, "m2", Type::I64),
                mk_local(5, "a2", Type::I64),
                mk_local(6, "res", Type::I64),
            ],
            vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(2),
                            Rvalue::Binary(
                                BinaryOp::Mul,
                                Operand::Copy(Place::Local(0)),
                                Operand::Copy(Place::Local(1)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(3),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(2)),
                                Operand::ConstInt(7, Type::I64),
                            ),
                        ),
                    ],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![
                        MirStmt::Assign(
                            Place::Local(4),
                            Rvalue::Binary(
                                BinaryOp::Mul,
                                Operand::Copy(Place::Local(1)),
                                Operand::Copy(Place::Local(0)),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(5),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(4)),
                                Operand::ConstInt(7, Type::I64),
                            ),
                        ),
                        MirStmt::Assign(
                            Place::Local(6),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(3)),
                                Operand::Copy(Place::Local(5)),
                            ),
                        ),
                    ],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(6)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        );

        let count_muls = |f: &MirFunction| -> usize {
            f.blocks
                .iter()
                .flat_map(|bb| bb.stmts.iter())
                .filter(|s| matches!(s, MirStmt::Assign(_, Rvalue::Binary(BinaryOp::Mul, ..))))
                .count()
        };

        // Release mode (overflow_checks = false): GVN deduplicates both Mul and Add + 7.
        let mut mir_release = mk_program(vec![func.clone()]);
        optimize_mir_with_options(&mut mir_release, false);
        assert_eq!(
            count_muls(&mir_release.functions[0]),
            1,
            "GVN must eliminate redundant commuted multiplication across blocks"
        );

        // Checked mode (overflow_checks = true): integer Mul/Add stay untouched.
        let mut mir_checked = mk_program(vec![func]);
        optimize_mir_with_options(&mut mir_checked, true);
        assert_eq!(
            count_muls(&mir_checked.functions[0]),
            2,
            "GVN must respect overflow_checks = true and not eliminate checked integer Mul"
        );
    }

    #[test]
    fn narrow_scalar_types_including_char_are_scalar_and_inlineable() {
        for ty in [
            Type::I8,
            Type::U8,
            Type::I16,
            Type::U16,
            Type::I32,
            Type::U32,
            Type::I64,
            Type::U64,
            Type::F32,
            Type::F64,
            Type::Bool,
            Type::Char,
            Type::Unit,
        ] {
            assert!(is_scalar_type(&ty), "{:?} must be classified as scalar", ty);
        }

        // Verify a char helper is inlined and constant-propagated.
        let id_char = mk_simple_fn(
            "id_char",
            vec![0],
            Type::Char,
            vec![mk_local(0, "c", Type::Char)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let caller = mk_simple_fn(
            "caller",
            vec![],
            Type::Char,
            vec![mk_local(0, "r", Type::Char)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(0),
                    callee: "id_char".to_string(),
                    args: vec![Operand::ConstInt('A' as i64, Type::Char)],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let mut mir = mk_program(vec![id_char, caller]);
        optimize_mir(&mut mir);
        let caller_fn = mir.functions.iter().find(|f| f.name == "caller").unwrap();
        assert!(
            matches!(
                caller_fn.blocks[0].terminator,
                Terminator::Return(Some(Operand::ConstInt(65, Type::Char)))
            ),
            "char helper should inline and propagate ConstInt('A', Char)"
        );
    }

    #[test]
    fn sccp_trivial_phi_does_not_trigger_spurious_change_or_ssa_bloat() {
        // Loop where `x` (param 0) is unchanged across the loop and `i` (local 1) is updated
        // via an opaque call. Even if a phi were created for a self-referencing value, SCCP
        // must not report a meaningful change when no constant/branch/cross-local folding occurs.
        let mut func = mk_simple_fn(
            "stable_loop",
            vec![0],
            Type::I64,
            vec![
                mk_local(0, "x", Type::I64),
                mk_local(1, "i", Type::I64),
                mk_local(2, "cond", Type::Bool),
            ],
            vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![MirStmt::Call {
                        dest: Some(1),
                        callee: "ext_init".to_string(),
                        args: vec![Operand::Copy(Place::Local(0))],
                    }],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![MirStmt::Call {
                        dest: Some(2),
                        callee: "ext_cond".to_string(),
                        args: vec![
                            Operand::Copy(Place::Local(0)),
                            Operand::Copy(Place::Local(1)),
                        ],
                    }],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(2)),
                        then_bb: 2,
                        else_bb: 3,
                    },
                    is_loop_header: true,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![MirStmt::Call {
                        dest: Some(1),
                        callee: "ext_step".to_string(),
                        args: vec![Operand::Copy(Place::Local(1))],
                    }],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: Some(1),
                },
                BasicBlock {
                    id: 3,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        );

        let addr_taken = compute_addr_taken(&func);
        let (mut ssa, dom) = crate::ssa::construct_ssa(&func, &addr_taken);
        // Inject a trivial phi `x_phi = phi(bb0: x_0, bb2: x_phi)` to verify trivial-phi removal
        // does not spuriously mark SCCP as changed.
        let param_val = ssa
            .vals
            .iter()
            .position(|v| matches!(v.def, crate::ssa::SsaDef::Param(0)))
            .unwrap();
        let triv_val = ssa.vals.len();
        ssa.vals.push(crate::ssa::SsaValInfo {
            orig_local: 0,
            ty: Type::I64,
            def: crate::ssa::SsaDef::Phi {
                block: 1,
                phi_idx: ssa.blocks[1].phis.len(),
            },
        });
        ssa.blocks[1].phis.push(crate::ssa::SsaPhi {
            dest: triv_val,
            orig_local: 0,
            args: vec![
                (0, crate::ssa::SsaOperand::Val(param_val)),
                (2, crate::ssa::SsaOperand::Val(triv_val)),
            ],
            removed: false,
        });
        // Use the trivial phi in bb1's call so operand substitution also runs on it.
        if let crate::ssa::SsaStmt::Call { args, .. } = &mut ssa.blocks[1].stmts[0] {
            args[0] = crate::ssa::SsaOperand::Val(triv_val);
        }

        let sccp = crate::sccp::run_sccp(&mut ssa, &func.locals, false);
        assert!(
            !sccp.changed,
            "trivial phi removal and same-local substitution must not report changed = true"
        );
        assert!(!sccp.cfg_changed, "CFG was not modified by SCCP");
        assert!(
            !crate::gvn::run_gvn(&mut ssa, &dom, &func.locals, false),
            "GVN should find no redundant expressions in stable_loop"
        );

        let before_locals = func.locals.len();
        optimize_function(&mut func, false);
        assert_eq!(
            func.locals.len(),
            before_locals,
            "unchanged function must not accumulate _ssa_* locals"
        );
        assert!(
            !func.locals.iter().any(|l| l.name.contains("_ssa__ssa_")),
            "nested _ssa__ssa_* locals must not be generated"
        );
    }

    #[test]
    fn compact_dead_locals_removes_unused_ssa_locals_and_remaps_refs() {
        let mut func = mk_simple_fn(
            "compact_test",
            vec![0, 1],
            Type::I64,
            vec![
                mk_local(0, "p0", Type::I64),
                mk_local(
                    1,
                    "ptr",
                    Type::RawPtr {
                        mutable: false,
                        inner: Box::new(Type::I64),
                    },
                ),
                mk_local(2, "_ssa_dead_a_1", Type::I64),
                mk_local(3, "_ssa_live_b_2", Type::I64),
                mk_local(4, "_inl_helper_dead", Type::I64),
                mk_local(5, "_ssa_live_c_3", Type::I64),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Call {
                        dest: Some(3),
                        callee: "produce".to_string(),
                        args: vec![Operand::Copy(Place::Local(0))],
                    },
                    MirStmt::Assign(
                        Place::Local(5),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::Move(3),
                            Operand::Copy(Place::Deref(1)),
                        ),
                    ),
                ],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(5)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        compact_dead_locals(&mut func);

        assert_eq!(func.params, vec![0, 1], "func.params indices must be preserved");
        assert_eq!(func.locals.len(), 4, "unused _ssa_* and _inl_* locals must be removed");
        for (idx, decl) in func.locals.iter().enumerate() {
            assert_eq!(decl.id, idx, "LocalDecl.id must match compacted index");
        }
        assert_eq!(func.locals[2].name, "_ssa_live_b_2");
        assert_eq!(func.locals[3].name, "_ssa_live_c_3");

        // Verify Call.dest, Place::Local, Operand::Move, Place::Deref, and Return were remapped.
        assert!(matches!(
            func.blocks[0].stmts[0],
            MirStmt::Call { dest: Some(2), .. }
        ));
        assert!(matches!(
            func.blocks[0].stmts[1],
            MirStmt::Assign(
                Place::Local(3),
                Rvalue::Binary(
                    BinaryOp::Add,
                    Operand::Move(2),
                    Operand::Copy(Place::Deref(1))
                )
            )
        ));
        assert!(matches!(
            func.blocks[0].terminator,
            Terminator::Return(Some(Operand::Copy(Place::Local(3))))
        ));
    }

    #[test]
    fn compact_dead_locals_removes_unused_user_and_temp_locals_and_remaps_params() {
        let mut func = mk_simple_fn(
            "compact_user_dead",
            vec![0, 3],
            Type::I64,
            vec![
                mk_local(0, "p0_unused", Type::I64),
                mk_local(1, "dead_user_var", Type::I64),
                mk_local(2, "_t0", Type::I64),
                mk_local(3, "p1_live", Type::I64),
                mk_local(4, "dead_temp", Type::I64),
                mk_local(5, "result", Type::I64),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Assign(
                    Place::Local(5),
                    Rvalue::Binary(
                        BinaryOp::Add,
                        Operand::Copy(Place::Local(3)),
                        Operand::ConstInt(1, Type::I64),
                    ),
                )],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(5)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        compact_dead_locals(&mut func);

        // Both parameters must be preserved (with p1_live remapped from 3 -> 1) and
        // all unreferenced non-parameter locals removed.
        assert_eq!(func.params, vec![0, 1]);
        assert_eq!(func.locals.len(), 3);
        assert_eq!(func.locals[0].name, "p0_unused");
        assert_eq!(func.locals[1].name, "p1_live");
        assert_eq!(func.locals[2].name, "result");
        for (idx, decl) in func.locals.iter().enumerate() {
            assert_eq!(decl.id, idx, "LocalDecl.id must match compacted index");
        }
        assert!(matches!(
            func.blocks[0].stmts[0],
            MirStmt::Assign(
                Place::Local(2),
                Rvalue::Binary(
                    BinaryOp::Add,
                    Operand::Copy(Place::Local(1)),
                    Operand::ConstInt(1, Type::I64),
                ),
            )
        ));
        assert!(matches!(
            func.blocks[0].terminator,
            Terminator::Return(Some(Operand::Copy(Place::Local(2))))
        ));
    }

    #[test]
    fn inline_small_functions_returns_only_dirty_callers_and_skips_large_fns() {
        let tiny = mk_simple_fn(
            "tiny",
            vec![0],
            Type::I64,
            vec![mk_local(0, "x", Type::I64), mk_local(1, "r", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Assign(
                    Place::Local(1),
                    Rvalue::Binary(
                        BinaryOp::Add,
                        Operand::Copy(Place::Local(0)),
                        Operand::ConstInt(1, Type::I64),
                    ),
                )],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let small_caller = mk_simple_fn(
            "small_caller",
            vec![0],
            Type::I64,
            vec![mk_local(0, "a", Type::I64), mk_local(1, "r", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(1),
                    callee: "tiny".to_string(),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let untouched = mk_simple_fn(
            "untouched",
            vec![0],
            Type::I64,
            vec![mk_local(0, "a", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        // Large function (>256 stmts) that calls `tiny` should be skipped by inlining.
        let mut large_stmts = Vec::with_capacity(260);
        for _ in 0..260 {
            large_stmts.push(MirStmt::Call {
                dest: Some(0),
                callee: "tiny".to_string(),
                args: vec![Operand::Copy(Place::Local(0))],
            });
        }
        let large_fn = mk_simple_fn(
            "large_fn",
            vec![0],
            Type::I64,
            vec![mk_local(0, "x", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: large_stmts,
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let mut mir = mk_program(vec![tiny, small_caller, untouched, large_fn]);
        let dirty = inline_small_functions(&mut mir, 8, 20);
        assert_eq!(
            dirty,
            vec![1],
            "only small_caller (index 1) should be reported dirty by inline_small_functions"
        );
        assert_eq!(
            mir.functions[3].locals.len(),
            1,
            "large_fn (>256 stmts) must not be inlined into or gain locals"
        );
    }

    #[test]
    fn coalesce_temps_skips_address_taken_and_aliasing_aggregate_calls() {
        let s_ty = Type::Struct("S".to_string());
        let ref_s_ty = Type::Ref {
            mutable: false,
            inner: Box::new(s_ty.clone()),
        };

        // Case 1: Address-taken destination `x = rev(&x)` must NOT coalesce.
        let mut f_ref = mk_simple_fn(
            "caller_ref",
            vec![0],
            s_ty.clone(),
            vec![
                mk_local(0, "x", s_ty.clone()),
                mk_local(1, "p", ref_s_ty),
                mk_local(2, "_tmp", s_ty.clone()),
            ],
            vec![BasicBlock {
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
                        dest: Some(2),
                        callee: "rev".to_string(),
                        args: vec![Operand::Copy(Place::Local(1))],
                    },
                    MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Move(2))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_ref);
        assert!(addr_taken[0]);
        assert!(
            !coalesce_temps(&mut f_ref, &addr_taken),
            "must not coalesce aggregate call into address-taken destination"
        );
        assert_eq!(f_ref.blocks[0].stmts.len(), 3);

        // Case 2: By-value self-argument `x = rev_val(x)` must NOT coalesce.
        let mut f_val = mk_simple_fn(
            "caller_val",
            vec![0],
            s_ty.clone(),
            vec![
                mk_local(0, "x", s_ty.clone()),
                mk_local(1, "_tmp", s_ty.clone()),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Call {
                        dest: Some(1),
                        callee: "rev_val".to_string(),
                        args: vec![Operand::Move(0)],
                    },
                    MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Move(1))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_val);
        assert!(
            !coalesce_temps(&mut f_val, &addr_taken),
            "must not coalesce aggregate call when destination appears in args"
        );
        assert_eq!(f_val.blocks[0].stmts.len(), 2);

        // Case 3: Non-aliasing aggregate call `dst = make(other)` MUST still coalesce.
        let mut f_ok = mk_simple_fn(
            "caller_ok",
            vec![0],
            s_ty.clone(),
            vec![
                mk_local(0, "other", s_ty.clone()),
                mk_local(1, "dst", s_ty.clone()),
                mk_local(2, "_tmp", s_ty.clone()),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Call {
                        dest: Some(2),
                        callee: "make".to_string(),
                        args: vec![Operand::Copy(Place::Local(0))],
                    },
                    MirStmt::Assign(Place::Local(1), Rvalue::Use(Operand::Move(2))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(1))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_ok);
        assert!(
            coalesce_temps(&mut f_ok, &addr_taken),
            "non-aliasing aggregate call should still coalesce"
        );
        assert_eq!(f_ok.blocks[0].stmts.len(), 1);
        assert!(matches!(
            f_ok.blocks[0].stmts[0],
            MirStmt::Call { dest: Some(1), .. }
        ));
    }

    #[test]
    fn coalesce_temps_skips_self_referential_aggregate_initializers() {
        let s_ty = Type::Struct("Pair".to_string());
        let arr_ty = Type::Array {
            elem: Box::new(Type::I64),
            len: 3,
        };

        // Case 1: Self-referential StructInit `s = Pair { a: s.b, b: s.a }` must NOT coalesce.
        let mut f_struct = mk_simple_fn(
            "swap_pair",
            vec![0],
            s_ty.clone(),
            vec![
                mk_local(0, "s", s_ty.clone()),
                mk_local(1, "_tmp", s_ty.clone()),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::StructInit {
                            name: "Pair".to_string(),
                            fields: vec![
                                (
                                    "a".to_string(),
                                    Operand::Copy(Place::Field {
                                        base: Box::new(Place::Local(0)),
                                        struct_name: "Pair".to_string(),
                                        field: "b".to_string(),
                                        through_ptr: false,
                                    }),
                                ),
                                (
                                    "b".to_string(),
                                    Operand::Copy(Place::Field {
                                        base: Box::new(Place::Local(0)),
                                        struct_name: "Pair".to_string(),
                                        field: "a".to_string(),
                                        through_ptr: false,
                                    }),
                                ),
                            ],
                        },
                    ),
                    MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Move(1))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_struct);
        assert!(
            !coalesce_temps(&mut f_struct, &addr_taken),
            "must not coalesce self-referential StructInit"
        );
        assert_eq!(f_struct.blocks[0].stmts.len(), 2);

        // Case 2: Self-referential ArrayInit `a = [a[2], a[1], a[0]]` must NOT coalesce.
        let mut f_arr = mk_simple_fn(
            "rev_arr",
            vec![0],
            arr_ty.clone(),
            vec![
                mk_local(0, "a", arr_ty.clone()),
                mk_local(1, "_tmp", arr_ty.clone()),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::ArrayInit {
                            elems: vec![
                                Operand::Copy(Place::Index {
                                    base: Box::new(Place::Local(0)),
                                    index: Box::new(Operand::ConstInt(2, Type::I64)),
                                    through_ptr: false,
                                    array_len: Some(3),
                                }),
                                Operand::Copy(Place::Index {
                                    base: Box::new(Place::Local(0)),
                                    index: Box::new(Operand::ConstInt(1, Type::I64)),
                                    through_ptr: false,
                                    array_len: Some(3),
                                }),
                                Operand::Copy(Place::Index {
                                    base: Box::new(Place::Local(0)),
                                    index: Box::new(Operand::ConstInt(0, Type::I64)),
                                    through_ptr: false,
                                    array_len: Some(3),
                                }),
                            ],
                            elem_ty: Type::I64,
                        },
                    ),
                    MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Move(1))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_arr);
        assert!(
            !coalesce_temps(&mut f_arr, &addr_taken),
            "must not coalesce self-referential ArrayInit"
        );
        assert_eq!(f_arr.blocks[0].stmts.len(), 2);

        // Case 3: Self-referential ArrayRepeat `a = [a[1]; 3]` must NOT coalesce.
        let mut f_rep = mk_simple_fn(
            "rep_arr",
            vec![0],
            arr_ty.clone(),
            vec![
                mk_local(0, "a", arr_ty.clone()),
                mk_local(1, "_tmp", arr_ty.clone()),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::ArrayRepeat {
                            value: Operand::Copy(Place::Index {
                                base: Box::new(Place::Local(0)),
                                index: Box::new(Operand::ConstInt(1, Type::I64)),
                                through_ptr: false,
                                array_len: Some(3),
                            }),
                            len: 3,
                            elem_ty: Type::I64,
                        },
                    ),
                    MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Move(1))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_rep);
        assert!(
            !coalesce_temps(&mut f_rep, &addr_taken),
            "must not coalesce self-referential ArrayRepeat"
        );
        assert_eq!(f_rep.blocks[0].stmts.len(), 2);

        // Case 4: Non-aliasing StructInit `dst = Pair { a: 1, b: 2 }` MUST still coalesce.
        let mut f_ok = mk_simple_fn(
            "init_pair",
            vec![],
            s_ty.clone(),
            vec![
                mk_local(0, "dst", s_ty.clone()),
                mk_local(1, "_tmp", s_ty.clone()),
            ],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::StructInit {
                            name: "Pair".to_string(),
                            fields: vec![
                                ("a".to_string(), Operand::ConstInt(1, Type::I64)),
                                ("b".to_string(), Operand::ConstInt(2, Type::I64)),
                            ],
                        },
                    ),
                    MirStmt::Assign(Place::Local(0), Rvalue::Use(Operand::Move(1))),
                ],
                terminator: Terminator::Return(Some(Operand::Move(0))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let addr_taken = compute_addr_taken(&f_ok);
        assert!(
            coalesce_temps(&mut f_ok, &addr_taken),
            "non-aliasing StructInit should still coalesce"
        );
        assert_eq!(f_ok.blocks[0].stmts.len(), 1);
        assert!(matches!(
            f_ok.blocks[0].stmts[0],
            MirStmt::Assign(Place::Local(0), Rvalue::StructInit { .. })
        ));
    }

    #[test]
    fn optimize_mir_inlines_three_level_helper_chain_at_opt_level_2() {
        let f_leaf = mk_simple_fn(
            "leaf",
            vec![0],
            Type::I64,
            vec![mk_local(0, "x", Type::I64), mk_local(1, "r", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Assign(
                    Place::Local(1),
                    Rvalue::Binary(
                        BinaryOp::Add,
                        Operand::Copy(Place::Local(0)),
                        Operand::ConstInt(7, Type::I64),
                    ),
                )],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let f_mid1 = mk_simple_fn(
            "mid1",
            vec![0],
            Type::I64,
            vec![mk_local(0, "x", Type::I64), mk_local(1, "r", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(1),
                    callee: "leaf".to_string(),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let f_mid2 = mk_simple_fn(
            "mid2",
            vec![0],
            Type::I64,
            vec![mk_local(0, "x", Type::I64), mk_local(1, "r", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(1),
                    callee: "mid1".to_string(),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let f_top = mk_simple_fn(
            "top",
            vec![0],
            Type::I64,
            vec![mk_local(0, "x", Type::I64), mk_local(1, "r", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![MirStmt::Call {
                    dest: Some(1),
                    callee: "mid2".to_string(),
                    args: vec![Operand::Copy(Place::Local(0))],
                }],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let mut mir = mk_program(vec![f_leaf, f_mid1, f_mid2, f_top]);
        optimize_mir_with_config(
            &mut mir,
            MirOptConfig {
                opt_level: 2,
                overflow_checks: false,
            },
        );
        let top = mir.functions.iter().find(|f| f.name == "top").unwrap();
        let has_calls = top
            .blocks
            .iter()
            .any(|bb| bb.stmts.iter().any(|s| matches!(s, MirStmt::Call { .. })));
        assert!(
            !has_calls,
            "3-round MIR inlining at opt_level=2 must eliminate all calls in top -> mid2 -> mid1 -> leaf"
        );
    }

    #[test]
    fn prune_unreachable_functions_keeps_live_and_fnaddr_and_skips_libraries() {
        let f_live = mk_simple_fn(
            "live_helper",
            vec![],
            Type::I64,
            vec![],
            vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Return(Some(Operand::ConstInt(1, Type::I64))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let f_indirect = mk_simple_fn(
            "indirect_cb",
            vec![],
            Type::I64,
            vec![],
            vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Return(Some(Operand::ConstInt(2, Type::I64))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let f_dead = mk_simple_fn(
            "dead_helper",
            vec![],
            Type::I64,
            vec![],
            vec![BasicBlock {
                id: 0,
                stmts: vec![],
                terminator: Terminator::Return(Some(Operand::ConstInt(3, Type::I64))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );
        let f_main = mk_simple_fn(
            "main",
            vec![],
            Type::I64,
            vec![mk_local(0, "a", Type::I64), mk_local(1, "fp", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Call {
                        dest: Some(0),
                        callee: "live_helper".to_string(),
                        args: vec![],
                    },
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Use(Operand::FnAddr("indirect_cb".to_string())),
                    ),
                ],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        // Library program (no `main`) must not prune anything.
        let mut lib_mir = mk_program(vec![f_live.clone(), f_dead.clone()]);
        prune_unreachable_functions(&mut lib_mir);
        assert_eq!(lib_mir.functions.len(), 2);

        // Binary program (with `main`) keeps main, live_helper, indirect_cb, and prunes dead_helper.
        let mut bin_mir = mk_program(vec![f_live, f_indirect, f_dead, f_main]);
        prune_unreachable_functions(&mut bin_mir);
        let names: Vec<&str> = bin_mir.functions.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["live_helper", "indirect_cb", "main"]);
    }

    #[test]
    fn bounds_check_retained_across_36_deep_reverse_numbered_if_else_chain() {
        // Build a 36-deep nested if/else chain where merge blocks are numbered in
        // descending block-ID order (innermost merge has highest ID, outermost merge has
        // lowest ID) so ascending block-ID traversal would stall after 32 sweeps.
        // The innermost branch assigns an out-of-bounds index (10) while the outer path
        // initializes index = 0; the final merge checks index < 4.
        const DEPTH: usize = 36;
        // Layout:
        //   0: entry (idx = 0; branch cond -> 1 else 2)
        //   For level k in 0..DEPTH:
        //     then_bb(k)  = 1 + 2 * k        (if k == DEPTH - 1: idx = 10; goto merge_bb(k))
        //     else_bb(k)  = 2 + 2 * k        (goto merge_bb(k))
        //     merge_bb(k) = 1 + 2 * DEPTH + k
        //   Merge chain flows in strictly decreasing block-ID order:
        //     merge_bb(DEPTH - 1) -> merge_bb(DEPTH - 2) -> ... -> merge_bb(0).
        let total_blocks = 1 + 3 * DEPTH;
        let merge_bb = |k: usize| 1 + 2 * DEPTH + k;
        let mut blocks = Vec::with_capacity(total_blocks);

        // Block 0: idx = 0; branch cond -> branch_bb(0) else else_bb(0)
        blocks.push(BasicBlock {
            id: 0,
            stmts: vec![MirStmt::Assign(
                Place::Local(1),
                Rvalue::Use(Operand::ConstInt(0, Type::I64)),
            )],
            terminator: Terminator::Branch {
                cond: Operand::Copy(Place::Local(0)),
                then_bb: 1,
                else_bb: 2,
            },
            is_loop_header: false,
            loop_latch_target: None,
        });

        for k in 0..DEPTH {
            let then_id = 1 + 2 * k;
            let else_id = 2 + 2 * k;
            if k + 1 < DEPTH {
                let next_then = 1 + 2 * (k + 1);
                let next_else = 2 + 2 * (k + 1);
                blocks.push(BasicBlock {
                    id: then_id,
                    stmts: vec![],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(0)),
                        then_bb: next_then,
                        else_bb: next_else,
                    },
                    is_loop_header: false,
                    loop_latch_target: None,
                });
            } else {
                // Innermost then-branch sets idx = 10 (out of bounds for len = 4).
                blocks.push(BasicBlock {
                    id: then_id,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Use(Operand::ConstInt(10, Type::I64)),
                    )],
                    terminator: Terminator::Goto(merge_bb(k)),
                    is_loop_header: false,
                    loop_latch_target: None,
                });
            }
            blocks.push(BasicBlock {
                id: else_id,
                stmts: vec![],
                terminator: Terminator::Goto(merge_bb(k)),
                is_loop_header: false,
                loop_latch_target: None,
            });
        }

        // Merge blocks in ascending index order: merge_bb(0) .. merge_bb(DEPTH - 1).
        // Each merge_bb(k) for k > 0 jumps to merge_bb(k - 1) (strictly decreasing block ID!).
        for k in 0..DEPTH {
            let id = merge_bb(k);
            if k == 0 {
                blocks.push(BasicBlock {
                    id,
                    stmts: vec![MirStmt::BoundsCheck {
                        index: Operand::Copy(Place::Local(1)),
                        len: 4,
                    }],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                });
            } else {
                blocks.push(BasicBlock {
                    id,
                    stmts: vec![],
                    terminator: Terminator::Goto(merge_bb(k - 1)),
                    is_loop_header: false,
                    loop_latch_target: None,
                });
            }
        }

        let func = mk_simple_fn(
            "deep_if_else_oob",
            vec![0],
            Type::I64,
            vec![mk_local(0, "cond", Type::Bool), mk_local(1, "idx", Type::I64)],
            blocks,
        );

        let mut direct_fn = func.clone();
        let addr_taken = vec![false; direct_fn.locals.len()];
        let changed = eliminate_bounds_checks(&mut direct_fn, &addr_taken);
        assert!(
            !changed,
            "eliminate_bounds_checks must not delete out-of-bounds check across 36-deep reverse-numbered merge chain"
        );
        assert!(
            direct_fn.blocks[merge_bb(0)]
                .stmts
                .iter()
                .any(|s| matches!(s, MirStmt::BoundsCheck { .. })),
            "BoundsCheck must remain in final merge block"
        );

        for opt_level in [1u8, 2u8] {
            let mut mir = mk_program(vec![func.clone()]);
            optimize_mir_with_config(
                &mut mir,
                MirOptConfig {
                    opt_level,
                    overflow_checks: false,
                },
            );
            let remaining_checks: usize = mir.functions[0]
                .blocks
                .iter()
                .flat_map(|bb| bb.stmts.iter())
                .filter(|s| matches!(s, MirStmt::BoundsCheck { .. }))
                .count();
            assert_eq!(
                remaining_checks, 1,
                "opt_level={opt_level} must retain BoundsCheck on 36-deep OOB branch"
            );
        }
    }

    #[test]
    fn bounds_check_retained_after_call_indirect_overwrites_index() {
        // idx is initialized to 0 (in bounds for len 4), then overwritten by CallIndirect.
        // BoundsCheck on idx must NOT be eliminated.
        let func = mk_simple_fn(
            "call_indirect_overwrite",
            vec![0],
            Type::I64,
            vec![mk_local(0, "fp", Type::I64), mk_local(1, "idx", Type::I64)],
            vec![BasicBlock {
                id: 0,
                stmts: vec![
                    MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Use(Operand::ConstInt(0, Type::I64)),
                    ),
                    MirStmt::CallIndirect {
                        dest: Some(1),
                        callee: Operand::Copy(Place::Local(0)),
                        args: vec![],
                    },
                    MirStmt::BoundsCheck {
                        index: Operand::Copy(Place::Local(1)),
                        len: 4,
                    },
                ],
                terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                is_loop_header: false,
                loop_latch_target: None,
            }],
        );

        let mut mir = mk_program(vec![func]);
        optimize_mir_with_config(
            &mut mir,
            MirOptConfig {
                opt_level: 2,
                overflow_checks: false,
            },
        );
        let remaining_checks: usize = mir.functions[0]
            .blocks
            .iter()
            .flat_map(|bb| bb.stmts.iter())
            .filter(|s| matches!(s, MirStmt::BoundsCheck { .. }))
            .count();
        assert_eq!(
            remaining_checks, 1,
            "CallIndirect overwriting a bounded index local must invalidate its RangeFact"
        );
    }

    #[test]
    fn bounds_check_eliminated_for_bounded_loop_induction_variable() {
        // Standard bounded loop: i = 0; while i < 8 { bounds_check(i, 8); i = i + 1; }
        // With RPO traversal and retreat-edge widening, the loop check must still be eliminated.
        let func = mk_simple_fn(
            "bounded_loop",
            vec![],
            Type::I64,
            vec![mk_local(0, "i", Type::I64), mk_local(1, "cond", Type::Bool)],
            vec![
                BasicBlock {
                    id: 0,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(0),
                        Rvalue::Use(Operand::ConstInt(0, Type::I64)),
                    )],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 1,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Binary(
                            BinaryOp::Lt,
                            Operand::Copy(Place::Local(0)),
                            Operand::ConstInt(8, Type::I64),
                        ),
                    )],
                    terminator: Terminator::Branch {
                        cond: Operand::Copy(Place::Local(1)),
                        then_bb: 2,
                        else_bb: 3,
                    },
                    is_loop_header: true,
                    loop_latch_target: Some(2),
                },
                BasicBlock {
                    id: 2,
                    stmts: vec![
                        MirStmt::BoundsCheck {
                            index: Operand::Copy(Place::Local(0)),
                            len: 8,
                        },
                        MirStmt::Assign(
                            Place::Local(0),
                            Rvalue::Binary(
                                BinaryOp::Add,
                                Operand::Copy(Place::Local(0)),
                                Operand::ConstInt(1, Type::I64),
                            ),
                        ),
                    ],
                    terminator: Terminator::Goto(1),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
                BasicBlock {
                    id: 3,
                    stmts: vec![],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(0)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                },
            ],
        );

        let mut direct_fn = func.clone();
        let addr_taken = vec![false; direct_fn.locals.len()];
        let changed = eliminate_bounds_checks(&mut direct_fn, &addr_taken);
        assert!(changed, "bounded loop induction variable check must be eliminated");
        let remaining_checks: usize = direct_fn
            .blocks
            .iter()
            .flat_map(|bb| bb.stmts.iter())
            .filter(|s| matches!(s, MirStmt::BoundsCheck { .. }))
            .count();
        assert_eq!(remaining_checks, 0);
    }
}

