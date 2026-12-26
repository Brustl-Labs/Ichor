use std::collections::HashMap;

use ichor_ast::{BinaryOp, UnaryOp};
use ichor_typeck::Type;

use crate::dom::DomTree;
use crate::opt::{is_scalar_type, normalize_int};
use crate::ssa::{
    for_each_stmt_operand_mut, for_each_term_operand_mut, rewrite_operand, SsaAssignDest,
    SsaFunction, SsaOperand, SsaRvalue, SsaStmt, SsaVal,
};
use crate::{BlockId, LocalDecl};

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum GvnOperand {
    Val(SsaVal),
    ConstInt(i64, TypeKey),
    ConstFloat(u64, TypeKey),
    ConstBool(bool),
    Unit,
}

/// Lightweight hashable/ordered wrapper for `Type` (derived `Hash`/`Eq` on `Type`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct TypeKey(Type);

impl PartialOrd for TypeKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TypeKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        format!("{:?}", self.0).cmp(&format!("{:?}", other.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum GvnKey {
    Binary(u8, GvnOperand, GvnOperand, TypeKey),
    Unary(u8, GvnOperand, TypeKey),
    Cast(GvnOperand, TypeKey, TypeKey),
}

fn binop_tag(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Add => 0,
        BinaryOp::Sub => 1,
        BinaryOp::Mul => 2,
        BinaryOp::Div => 3,
        BinaryOp::Rem => 4,
        BinaryOp::Eq => 5,
        BinaryOp::Ne => 6,
        BinaryOp::Lt => 7,
        BinaryOp::Le => 8,
        BinaryOp::Gt => 9,
        BinaryOp::Ge => 10,
        BinaryOp::And => 11,
        BinaryOp::Or => 12,
        BinaryOp::BitAnd => 13,
        BinaryOp::BitOr => 14,
        BinaryOp::BitXor => 15,
        BinaryOp::Shl => 16,
        BinaryOp::Shr => 17,
    }
}

fn unop_tag(op: UnaryOp) -> u8 {
    match op {
        UnaryOp::Neg => 0,
        UnaryOp::Not => 1,
        UnaryOp::BitNot => 2,
    }
}

fn is_commutative(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Add
            | BinaryOp::Mul
            | BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::And
            | BinaryOp::Or
            | BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
    )
}

fn resolve_val(mut v: SsaVal, val_rep: &HashMap<SsaVal, SsaVal>) -> SsaVal {
    for _ in 0..16 {
        if let Some(&next) = val_rep.get(&v) {
            if next == v {
                break;
            }
            v = next;
        } else {
            break;
        }
    }
    v
}

fn operand_to_gvn(op: &SsaOperand, val_rep: &HashMap<SsaVal, SsaVal>) -> Option<GvnOperand> {
    match op {
        SsaOperand::Val(v) => Some(GvnOperand::Val(resolve_val(*v, val_rep))),
        SsaOperand::ConstInt(v, ty) => Some(GvnOperand::ConstInt(
            normalize_int(*v, ty),
            TypeKey(ty.clone()),
        )),
        SsaOperand::ConstFloat(f, ty) => {
            let bits = if *ty == Type::F32 {
                ((*f as f32) as f64).to_bits()
            } else {
                f.to_bits()
            };
            Some(GvnOperand::ConstFloat(bits, TypeKey(ty.clone())))
        }
        SsaOperand::ConstBool(b) => Some(GvnOperand::ConstBool(*b)),
        SsaOperand::Unit => Some(GvnOperand::Unit),
        _ => None,
    }
}

fn rvalue_to_gvn_key(
    rval: &SsaRvalue,
    dest_ty: &Type,
    ssa: &SsaFunction,
    locals: &[LocalDecl],
    overflow_checks: bool,
    val_rep: &HashMap<SsaVal, SsaVal>,
) -> Option<GvnKey> {
    if !is_scalar_type(dest_ty) {
        return None;
    }
    match rval {
        SsaRvalue::Binary(op, lhs, rhs) => {
            let lhs_ty = ssa.operand_type(lhs, locals)?;
            // Exclude potentially trapping integer division/remainder, and checked integer arithmetic
            // when overflow_checks is enabled.
            if matches!(op, BinaryOp::Div | BinaryOp::Rem) && !lhs_ty.is_float() {
                return None;
            }
            if overflow_checks
                && matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul)
                && lhs_ty.is_integer()
            {
                return None;
            }
            let mut l = operand_to_gvn(lhs, val_rep)?;
            let mut r = operand_to_gvn(rhs, val_rep)?;
            if is_commutative(*op) && r < l {
                std::mem::swap(&mut l, &mut r);
            }
            Some(GvnKey::Binary(binop_tag(*op), l, r, TypeKey(dest_ty.clone())))
        }
        SsaRvalue::Unary(op, inner) => {
            let inner_ty = ssa.operand_type(inner, locals)?;
            if overflow_checks && *op == UnaryOp::Neg && inner_ty.is_integer() {
                return None;
            }
            let k = operand_to_gvn(inner, val_rep)?;
            Some(GvnKey::Unary(unop_tag(*op), k, TypeKey(dest_ty.clone())))
        }
        SsaRvalue::Cast(inner, target_ty) => {
            if !is_scalar_type(target_ty) {
                return None;
            }
            let src_ty = ssa.operand_type(inner, locals)?;
            if !is_scalar_type(&src_ty) {
                return None;
            }
            let k = operand_to_gvn(inner, val_rep)?;
            Some(GvnKey::Cast(
                k,
                TypeKey(src_ty),
                TypeKey(target_ty.clone()),
            ))
        }
        _ => None,
    }
}

/// Runs dominator-tree Scoped Global Value Numbering (GVN) over `ssa`.
/// Replaces redundant pure binary, unary, and cast expressions (as well as identical phis)
/// with dominating SSA values. Returns `true` if `ssa` was modified.
pub(crate) fn run_gvn(
    ssa: &mut SsaFunction,
    locals: &[LocalDecl],
    overflow_checks: bool,
) -> bool {
    if ssa.blocks.is_empty() {
        return false;
    }

    let dom = ssa.compute_dom_tree();
    let mut expr_map: HashMap<GvnKey, SsaVal> = HashMap::new();
    let mut scope_stack: Vec<Vec<GvnKey>> = Vec::new();
    let mut val_rep: HashMap<SsaVal, SsaVal> = HashMap::new();
    let mut changed = false;

    #[allow(clippy::too_many_arguments)]
    fn dfs_gvn(
        b: BlockId,
        dom: &DomTree,
        ssa: &mut SsaFunction,
        locals: &[LocalDecl],
        overflow_checks: bool,
        expr_map: &mut HashMap<GvnKey, SsaVal>,
        scope_stack: &mut Vec<Vec<GvnKey>>,
        val_rep: &mut HashMap<SsaVal, SsaVal>,
        changed: &mut bool,
    ) {
        scope_stack.push(Vec::new());

        // 1. Deduplicate identical phis within block `b`.
        let mut phi_map: HashMap<(TypeKey, Vec<(BlockId, GvnOperand)>), SsaVal> = HashMap::new();
        for phi in &mut ssa.blocks[b].phis {
            if phi.removed {
                continue;
            }
            let mut key_args: Option<Vec<(BlockId, GvnOperand)>> =
                Some(Vec::with_capacity(phi.args.len()));
            for (pred, arg) in &mut phi.args {
                if rewrite_operand(arg, &mut |op| {
                    if let SsaOperand::Val(v) = *op {
                        let c = resolve_val(v, val_rep);
                        if c != v {
                            *op = SsaOperand::Val(c);
                            return true;
                        }
                    }
                    false
                }) {
                    *changed = true;
                }
                if let Some(ref mut vec) = key_args {
                    if let Some(gv) = operand_to_gvn(arg, val_rep) {
                        vec.push((*pred, gv));
                    } else {
                        key_args = None;
                    }
                }
            }
            if let Some(mut ka) = key_args {
                ka.sort_unstable();
                let key = (TypeKey(ssa.vals[phi.dest].ty.clone()), ka);
                if let Some(&leader) = phi_map.get(&key) {
                    let canon = resolve_val(leader, val_rep);
                    phi.removed = true;
                    val_rep.insert(phi.dest, canon);
                    *changed = true;
                } else {
                    phi_map.insert(key, phi.dest);
                }
            }
        }

        // 2. Value-number statements in `b`.
        let num_stmts = ssa.blocks[b].stmts.len();
        for stmt_idx in 0..num_stmts {
            // Rewrite operands using active replacements.
            for_each_stmt_operand_mut(&mut ssa.blocks[b].stmts[stmt_idx], &mut |op| {
                if rewrite_operand(op, &mut |inner| {
                    if let SsaOperand::Val(v) = *inner {
                        let c = resolve_val(v, val_rep);
                        if c != v {
                            *inner = SsaOperand::Val(c);
                            return true;
                        }
                    }
                    false
                }) {
                    *changed = true;
                }
            });

            // Check if statement defines a promotable SSA value with a pure expression.
            let assign_dest = match &ssa.blocks[b].stmts[stmt_idx] {
                SsaStmt::Assign(SsaAssignDest::Val(dest), _) => Some(*dest),
                _ => None,
            };
            if let Some(dest) = assign_dest {
                let dest_ty = ssa.vals[dest].ty.clone();
                if let SsaStmt::Assign(_, SsaRvalue::Use(SsaOperand::Val(src))) =
                    &ssa.blocks[b].stmts[stmt_idx]
                {
                    let canon = resolve_val(*src, val_rep);
                    if canon != dest {
                        val_rep.insert(dest, canon);
                    }
                    continue;
                }

                let maybe_key = if let SsaStmt::Assign(_, rval) = &ssa.blocks[b].stmts[stmt_idx] {
                    rvalue_to_gvn_key(rval, &dest_ty, ssa, locals, overflow_checks, val_rep)
                } else {
                    None
                };

                if let Some(key) = maybe_key {
                    if let Some(&leader) = expr_map.get(&key) {
                        let canon = resolve_val(leader, val_rep);
                        if let SsaStmt::Assign(_, rval) = &mut ssa.blocks[b].stmts[stmt_idx] {
                            *rval = SsaRvalue::Use(SsaOperand::Val(canon));
                        }
                        val_rep.insert(dest, canon);
                        *changed = true;
                    } else {
                        expr_map.insert(key.clone(), dest);
                        scope_stack.last_mut().unwrap().push(key);
                    }
                }
            }
        }

        // 3. Rewrite operands in terminator.
        for_each_term_operand_mut(&mut ssa.blocks[b].terminator, &mut |op| {
            if rewrite_operand(op, &mut |inner| {
                if let SsaOperand::Val(v) = *inner {
                    let c = resolve_val(v, val_rep);
                    if c != v {
                        *inner = SsaOperand::Val(c);
                        return true;
                    }
                }
                false
            }) {
                *changed = true;
            }
        });

        // 4. Rewrite outgoing phi arguments from `b` in all successors.
        for &succ in &dom.succs[b] {
            for phi in &mut ssa.blocks[succ].phis {
                if phi.removed {
                    continue;
                }
                let phi_orig = phi.orig_local;
                for (pred, arg) in &mut phi.args {
                    if *pred == b {
                        let prev_val = match *arg {
                            SsaOperand::Val(v) => Some(v),
                            _ => None,
                        };
                        if rewrite_operand(arg, &mut |inner| {
                            if let SsaOperand::Val(v) = *inner {
                                let c = resolve_val(v, val_rep);
                                if c != v {
                                    *inner = SsaOperand::Val(c);
                                    return true;
                                }
                            }
                            false
                        }) {
                            let is_same_local_copy = matches!(
                                prev_val,
                                Some(v) if ssa.vals[v].orig_local == phi_orig
                            );
                            if !is_same_local_copy {
                                *changed = true;
                            }
                        }
                    }
                }
            }
        }

        // 5. Recurse on dominator tree children.
        for &child in &dom.dom_children[b] {
            dfs_gvn(
                child,
                dom,
                ssa,
                locals,
                overflow_checks,
                expr_map,
                scope_stack,
                val_rep,
                changed,
            );
        }

        // 6. Pop scope.
        if let Some(keys) = scope_stack.pop() {
            for k in keys {
                expr_map.remove(&k);
            }
        }
    }

    dfs_gvn(
        0,
        &dom,
        ssa,
        locals,
        overflow_checks,
        &mut expr_map,
        &mut scope_stack,
        &mut val_rep,
        &mut changed,
    );

    changed
}
