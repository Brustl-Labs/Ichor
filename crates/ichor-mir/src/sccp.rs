use std::collections::{HashSet, VecDeque};

use ichor_ast::BinaryOp;

use crate::opt::{fold_binary_const, fold_cast_const, fold_unary_const, ConstVal};
use crate::ssa::{
    for_each_stmt_operand, for_each_stmt_operand_mut, for_each_term_operand,
    for_each_term_operand_mut, rewrite_operand, visit_operand_vals, SsaAssignDest, SsaCallDest,
    SsaDef, SsaFunction, SsaOperand, SsaRvalue, SsaStmt, SsaTerminator, SsaVal,
};
use crate::{BlockId, LocalDecl};

#[derive(Debug, Clone)]
enum LatticeVal {
    Top,
    Const(ConstVal),
    Bottom,
}

impl LatticeVal {
    fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (LatticeVal::Top, LatticeVal::Top) | (LatticeVal::Bottom, LatticeVal::Bottom) => true,
            (LatticeVal::Const(a), LatticeVal::Const(b)) => a.same_const(b),
            _ => false,
        }
    }

    fn meet(a: &Self, b: &Self) -> Self {
        match (a, b) {
            (LatticeVal::Top, x) | (x, LatticeVal::Top) => x.clone(),
            (LatticeVal::Const(c1), LatticeVal::Const(c2)) if c1.same_const(c2) => {
                LatticeVal::Const(c1.clone())
            }
            _ => LatticeVal::Bottom,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum UseSite {
    Phi { block: BlockId, phi_idx: usize },
    Stmt { block: BlockId, stmt_idx: usize },
    Term { block: BlockId },
}

fn eval_operand(op: &SsaOperand, val_state: &[LatticeVal]) -> LatticeVal {
    match op {
        SsaOperand::Val(v) => val_state[*v].clone(),
        SsaOperand::ConstInt(v, ty) => LatticeVal::Const(ConstVal::int(*v, ty.clone())),
        SsaOperand::ConstFloat(f, ty) => LatticeVal::Const(ConstVal::float(*f, ty.clone())),
        SsaOperand::ConstBool(b) => LatticeVal::Const(ConstVal::Bool(*b)),
        SsaOperand::Unit => LatticeVal::Const(ConstVal::Unit),
        _ => LatticeVal::Bottom,
    }
}

fn eval_rvalue(rval: &SsaRvalue, val_state: &[LatticeVal], overflow_checks: bool) -> LatticeVal {
    match rval {
        SsaRvalue::Use(op) => eval_operand(op, val_state),
        SsaRvalue::Unary(uop, op) => match eval_operand(op, val_state) {
            LatticeVal::Top => LatticeVal::Top,
            LatticeVal::Const(c) => match fold_unary_const(*uop, &c, overflow_checks) {
                Some(res) => LatticeVal::Const(res),
                None => LatticeVal::Bottom,
            },
            LatticeVal::Bottom => LatticeVal::Bottom,
        },
        SsaRvalue::Binary(bop, lhs, rhs) => {
            let lv = eval_operand(lhs, val_state);
            let rv = eval_operand(rhs, val_state);
            match (&lv, &rv) {
                (LatticeVal::Const(c1), LatticeVal::Const(c2)) => {
                    match fold_binary_const(*bop, c1, c2, overflow_checks) {
                        Some(res) => LatticeVal::Const(res),
                        None => LatticeVal::Bottom,
                    }
                }
                // Pure boolean absorbing identities (both operands already evaluated in MIR).
                (LatticeVal::Const(ConstVal::Bool(false)), _)
                | (_, LatticeVal::Const(ConstVal::Bool(false)))
                    if *bop == BinaryOp::And =>
                {
                    LatticeVal::Const(ConstVal::Bool(false))
                }
                (LatticeVal::Const(ConstVal::Bool(true)), _)
                | (_, LatticeVal::Const(ConstVal::Bool(true)))
                    if *bop == BinaryOp::Or =>
                {
                    LatticeVal::Const(ConstVal::Bool(true))
                }
                (LatticeVal::Bottom, _) | (_, LatticeVal::Bottom) => LatticeVal::Bottom,
                _ => LatticeVal::Top,
            }
        }
        SsaRvalue::Cast(op, target_ty) => match eval_operand(op, val_state) {
            LatticeVal::Top => LatticeVal::Top,
            LatticeVal::Const(c) => match fold_cast_const(&c, target_ty) {
                Some(res) => LatticeVal::Const(res),
                None => LatticeVal::Bottom,
            },
            LatticeVal::Bottom => LatticeVal::Bottom,
        },
        _ => LatticeVal::Bottom,
    }
}

/// Result of running SCCP over an `SsaFunction`.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SccpResult {
    pub(crate) changed: bool,
    pub(crate) cfg_changed: bool,
}

/// Runs Wegman-Zadeck Sparse Conditional Constant Propagation (SCCP) and SSA copy/trivial-phi
/// simplification over `ssa`. Returns whether `ssa` had a meaningful simplification and whether
/// the CFG (reachable blocks or branch targets) was modified.
pub(crate) fn run_sccp(
    ssa: &mut SsaFunction,
    _locals: &[LocalDecl],
    overflow_checks: bool,
) -> SccpResult {
    let num_blocks = ssa.blocks.len();
    let num_vals = ssa.vals.len();
    if num_blocks == 0 {
        return SccpResult::default();
    }

    // 1. Build def-use lists for sparse propagation.
    let mut uses: Vec<Vec<UseSite>> = vec![Vec::new(); num_vals];
    for (b, bb) in ssa.blocks.iter().enumerate() {
        for (phi_idx, phi) in bb.phis.iter().enumerate() {
            if phi.removed {
                continue;
            }
            for (_, arg) in &phi.args {
                visit_operand_vals(arg, &mut |v| {
                    uses[v].push(UseSite::Phi { block: b, phi_idx });
                });
            }
        }
        for (stmt_idx, stmt) in bb.stmts.iter().enumerate() {
            for_each_stmt_operand(stmt, &mut |op| {
                visit_operand_vals(op, &mut |v| {
                    uses[v].push(UseSite::Stmt { block: b, stmt_idx });
                });
            });
        }
        for_each_term_operand(&bb.terminator, &mut |op| {
            visit_operand_vals(op, &mut |v| {
                uses[v].push(UseSite::Term { block: b });
            });
        });
    }

    // 2. Initialize lattice state and dual worklists.
    let mut val_state: Vec<LatticeVal> = ssa
        .vals
        .iter()
        .map(|info| match info.def {
            SsaDef::Param(_) | SsaDef::Undef => LatticeVal::Bottom,
            SsaDef::Phi { .. } | SsaDef::Stmt { .. } => LatticeVal::Top,
        })
        .collect();

    let mut exec_block = vec![false; num_blocks];
    let mut exec_edge: HashSet<(BlockId, BlockId)> = HashSet::new();
    let mut cfg_worklist: VecDeque<(Option<BlockId>, BlockId)> = VecDeque::new();
    let mut ssa_worklist: VecDeque<SsaVal> = VecDeque::new();
    cfg_worklist.push_back((None, 0));

    let update_val = |v: SsaVal,
                      new_lat: LatticeVal,
                      val_state: &mut [LatticeVal],
                      ssa_worklist: &mut VecDeque<SsaVal>| {
        let merged = LatticeVal::meet(&val_state[v], &new_lat);
        if !merged.same(&val_state[v]) {
            val_state[v] = merged;
            ssa_worklist.push_back(v);
        }
    };

    let eval_phi_node = |b: BlockId,
                         phi_idx: usize,
                         ssa: &SsaFunction,
                         exec_edge: &HashSet<(BlockId, BlockId)>,
                         val_state: &mut [LatticeVal],
                         ssa_worklist: &mut VecDeque<SsaVal>| {
        let phi = &ssa.blocks[b].phis[phi_idx];
        if phi.removed {
            return;
        }
        let mut acc = LatticeVal::Top;
        for (pred, arg) in &phi.args {
            if exec_edge.contains(&(*pred, b)) {
                let lat = eval_operand(arg, val_state);
                acc = LatticeVal::meet(&acc, &lat);
            }
        }
        update_val(phi.dest, acc, val_state, ssa_worklist);
    };

    let eval_stmt_node = |b: BlockId,
                          stmt_idx: usize,
                          ssa: &SsaFunction,
                          val_state: &mut [LatticeVal],
                          ssa_worklist: &mut VecDeque<SsaVal>| {
        match &ssa.blocks[b].stmts[stmt_idx] {
            SsaStmt::Assign(SsaAssignDest::Val(dest), rval) => {
                let lat = eval_rvalue(rval, val_state, overflow_checks);
                update_val(*dest, lat, val_state, ssa_worklist);
            }
            SsaStmt::Call {
                dest: SsaCallDest::Val(dest),
                ..
            }
            | SsaStmt::CallIndirect {
                dest: SsaCallDest::Val(dest),
                ..
            } => {
                update_val(*dest, LatticeVal::Bottom, val_state, ssa_worklist);
            }
            _ => {}
        }
    };

    let eval_term_node = |b: BlockId,
                          ssa: &SsaFunction,
                          val_state: &[LatticeVal],
                          cfg_worklist: &mut VecDeque<(Option<BlockId>, BlockId)>| {
        match &ssa.blocks[b].terminator {
            SsaTerminator::Goto(t) => {
                if *t < num_blocks {
                    cfg_worklist.push_back((Some(b), *t));
                }
            }
            SsaTerminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => match eval_operand(cond, val_state) {
                LatticeVal::Const(ConstVal::Bool(true)) => {
                    if *then_bb < num_blocks {
                        cfg_worklist.push_back((Some(b), *then_bb));
                    }
                }
                LatticeVal::Const(ConstVal::Bool(false)) => {
                    if *else_bb < num_blocks {
                        cfg_worklist.push_back((Some(b), *else_bb));
                    }
                }
                LatticeVal::Bottom => {
                    if *then_bb < num_blocks {
                        cfg_worklist.push_back((Some(b), *then_bb));
                    }
                    if *else_bb < num_blocks {
                        cfg_worklist.push_back((Some(b), *else_bb));
                    }
                }
                LatticeVal::Top | LatticeVal::Const(_) => {}
            },
            SsaTerminator::Return(_) | SsaTerminator::Unreachable | SsaTerminator::Trap => {}
        }
    };

    // 3. Fixed-point propagation loop.
    while !cfg_worklist.is_empty() || !ssa_worklist.is_empty() {
        while let Some((pred_opt, target)) = cfg_worklist.pop_front() {
            if let Some(pred) = pred_opt {
                if !exec_edge.insert((pred, target)) {
                    continue;
                }
            }
            // Re-evaluate all phis in target whenever a new incoming edge becomes executable.
            let num_phis = ssa.blocks[target].phis.len();
            for phi_idx in 0..num_phis {
                eval_phi_node(
                    target,
                    phi_idx,
                    ssa,
                    &exec_edge,
                    &mut val_state,
                    &mut ssa_worklist,
                );
            }
            if !exec_block[target] {
                exec_block[target] = true;
                let num_stmts = ssa.blocks[target].stmts.len();
                for stmt_idx in 0..num_stmts {
                    eval_stmt_node(target, stmt_idx, ssa, &mut val_state, &mut ssa_worklist);
                }
                eval_term_node(target, ssa, &val_state, &mut cfg_worklist);
            }
        }

        while let Some(v) = ssa_worklist.pop_front() {
            for &site in &uses[v] {
                match site {
                    UseSite::Phi { block, phi_idx } => {
                        if exec_block[block] {
                            eval_phi_node(
                                block,
                                phi_idx,
                                ssa,
                                &exec_edge,
                                &mut val_state,
                                &mut ssa_worklist,
                            );
                        }
                    }
                    UseSite::Stmt { block, stmt_idx } => {
                        if exec_block[block] {
                            eval_stmt_node(
                                block,
                                stmt_idx,
                                ssa,
                                &mut val_state,
                                &mut ssa_worklist,
                            );
                        }
                    }
                    UseSite::Term { block } => {
                        if exec_block[block] {
                            eval_term_node(block, ssa, &val_state, &mut cfg_worklist);
                        }
                    }
                }
            }
        }
    }

    // 4. Apply SCCP findings: prune dead edges/blocks, replace constants, simplify copies & trivial phis.
    let mut changed = false;
    let mut cfg_changed = false;

    for b in 0..num_blocks {
        if !exec_block[b] {
            let bb = &mut ssa.blocks[b];
            if !bb.stmts.is_empty()
                || !bb.phis.is_empty()
                || !matches!(bb.terminator, SsaTerminator::Unreachable)
            {
                bb.phis.clear();
                bb.stmts.clear();
                bb.terminator = SsaTerminator::Unreachable;
                bb.is_loop_header = false;
                bb.loop_latch_target = None;
                changed = true;
                cfg_changed = true;
            }
            continue;
        }

        // Fold constant branches with only one executable outgoing edge.
        if let SsaTerminator::Branch {
            then_bb, else_bb, ..
        } = ssa.blocks[b].terminator
        {
            let then_exec = exec_edge.contains(&(b, then_bb));
            let else_exec = exec_edge.contains(&(b, else_bb));
            if then_exec && !else_exec {
                ssa.blocks[b].terminator = SsaTerminator::Goto(then_bb);
                changed = true;
                cfg_changed = true;
            } else if !then_exec && else_exec {
                ssa.blocks[b].terminator = SsaTerminator::Goto(else_bb);
                changed = true;
                cfg_changed = true;
            }
        }

        // Remove non-executable incoming edges from phis.
        for phi in &mut ssa.blocks[b].phis {
            let before = phi.args.len();
            phi.args.retain(|(pred, _)| exec_edge.contains(&(*pred, b)));
            if phi.args.len() != before {
                changed = true;
            }
        }
    }

    // Build replacement table from constants, SSA copies, and trivial phis.
    let mut replacements: Vec<Option<SsaOperand>> = vec![None; num_vals];
    for (v, lat) in val_state.iter().enumerate() {
        if let LatticeVal::Const(c) = lat {
            replacements[v] = Some(c.to_ssa_operand());
        }
    }

    let resolve_op = |op: &SsaOperand, reps: &[Option<SsaOperand>]| -> SsaOperand {
        let mut cur = op.clone();
        for _ in 0..16 {
            if let SsaOperand::Val(v) = cur {
                if let Some(next) = &reps[v] {
                    cur = next.clone();
                    continue;
                }
            }
            break;
        }
        cur
    };

    let same_simple_op = |a: &SsaOperand, b: &SsaOperand| -> bool {
        match (a, b) {
            (SsaOperand::Val(x), SsaOperand::Val(y)) => x == y,
            (SsaOperand::ConstInt(x, tx), SsaOperand::ConstInt(y, ty)) => x == y && tx == ty,
            (SsaOperand::ConstFloat(x, tx), SsaOperand::ConstFloat(y, ty)) => {
                x.to_bits() == y.to_bits() && tx == ty
            }
            (SsaOperand::ConstBool(x), SsaOperand::ConstBool(y)) => x == y,
            (SsaOperand::Unit, SsaOperand::Unit) => true,
            _ => false,
        }
    };

    // Iteratively discover copy statements and trivial phis.
    for _ in 0..8 {
        let mut discovered = false;
        for b in 0..num_blocks {
            if !exec_block[b] {
                continue;
            }
            for phi in &mut ssa.blocks[b].phis {
                if phi.removed {
                    continue;
                }
                if replacements[phi.dest].is_some() {
                    phi.removed = true;
                    discovered = true;
                    continue;
                }
                let mut unique: Option<SsaOperand> = None;
                let mut all_same = true;
                for (_, arg) in &phi.args {
                    let resolved = resolve_op(arg, &replacements);
                    if matches!(resolved, SsaOperand::Val(v) if v == phi.dest) {
                        continue;
                    }
                    match &unique {
                        None => unique = Some(resolved),
                        Some(u) => {
                            if !same_simple_op(u, &resolved) {
                                all_same = false;
                                break;
                            }
                        }
                    }
                }
                if all_same {
                    if let Some(u) = unique {
                        replacements[phi.dest] = Some(u);
                        phi.removed = true;
                        discovered = true;
                    }
                }
            }

            for stmt in &ssa.blocks[b].stmts {
                if let SsaStmt::Assign(SsaAssignDest::Val(dest), SsaRvalue::Use(op)) = stmt {
                    if replacements[*dest].is_some() {
                        continue;
                    }
                    let resolved = resolve_op(op, &replacements);
                    let can_alias = match &resolved {
                        SsaOperand::Val(src) => *src != *dest,
                        SsaOperand::ConstInt(_, _)
                        | SsaOperand::ConstFloat(_, _)
                        | SsaOperand::ConstBool(_)
                        | SsaOperand::Unit => true,
                        _ => false,
                    };
                    if can_alias {
                        replacements[*dest] = Some(resolved);
                        discovered = true;
                    }
                }
            }
        }
        if !discovered {
            break;
        }
    }

    // Substitute replacements into all reachable blocks' phis, statements, and terminators.
    // Only report a meaningful MIR change when substituting a constant or an SSA value from
    // a different original local (not trivial same-local SSA renaming).
    let vals = &ssa.vals;
    let subst_meaningful = |op: &mut SsaOperand, meaningful: &mut bool| -> bool {
        if let SsaOperand::Val(v) = *op {
            if replacements[v].is_some() {
                let rep = resolve_op(op, &replacements);
                if !same_simple_op(op, &rep) {
                    let same_local = matches!(
                        rep,
                        SsaOperand::Val(new_v)
                            if vals[v].orig_local == vals[new_v].orig_local
                    );
                    if !same_local {
                        *meaningful = true;
                    }
                    *op = rep;
                    return true;
                }
            }
        }
        false
    };

    for b in 0..num_blocks {
        if !exec_block[b] {
            continue;
        }
        for phi in &mut ssa.blocks[b].phis {
            if phi.removed {
                continue;
            }
            for (_, arg) in &mut phi.args {
                rewrite_operand(arg, &mut |inner| subst_meaningful(inner, &mut changed));
            }
        }
        for stmt in &mut ssa.blocks[b].stmts {
            // If a statement defines a constant value, fold the RHS directly to Use(Const).
            if let SsaStmt::Assign(SsaAssignDest::Val(dest), rval) = stmt {
                if let LatticeVal::Const(c) = &val_state[*dest] {
                    let already_const = matches!(
                        rval,
                        SsaRvalue::Use(
                            SsaOperand::ConstInt(_, _)
                                | SsaOperand::ConstFloat(_, _)
                                | SsaOperand::ConstBool(_)
                                | SsaOperand::Unit
                        )
                    );
                    if !already_const {
                        *rval = SsaRvalue::Use(c.to_ssa_operand());
                        changed = true;
                        continue;
                    }
                }
            }
            for_each_stmt_operand_mut(stmt, &mut |op| {
                rewrite_operand(op, &mut |inner| subst_meaningful(inner, &mut changed));
            });
        }
        for_each_term_operand_mut(&mut ssa.blocks[b].terminator, &mut |op| {
            rewrite_operand(op, &mut |inner| subst_meaningful(inner, &mut changed));
        });
    }

    SccpResult {
        changed,
        cfg_changed,
    }
}
