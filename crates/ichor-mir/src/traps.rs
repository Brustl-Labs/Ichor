use std::collections::HashMap;

use ichor_ast::BinaryOp;
use ichor_typeck::{StructInfo, Type};

use crate::{
    AliasMeta, BasicBlock, BlockId, LocalDecl, LocalId, MirFunction, MirProgram, MirStatic,
    MirStmt, Operand, Place, Rvalue, Terminator,
};

/// Shared MIR pass that lowers integer division/remainder trap guards and
/// shift-count width masks before optimization and backend codegen.
///
/// - Before integer `BinaryOp::Div` and `BinaryOp::Rem`, inserts explicit
///   zero-divisor checks and (for signed integer types) `INT_MIN / -1` overflow
///   checks branching to a `Terminator::Trap` block.
/// - Before integer `BinaryOp::Shl` and `BinaryOp::Shr`, masks the shift count
///   modulo the operand bit width (`bit_width - 1`).
/// - Preserves `BasicBlock` index invariants (`blocks[i].id == i`),
///   `is_loop_header`, and `loop_latch_target` metadata across block splits.
pub fn lower_arithmetic_traps(mir: &mut MirProgram) {
    let struct_map: HashMap<String, StructInfo> = mir
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.clone()))
        .collect();
    let static_map: HashMap<String, Type> = mir
        .statics
        .iter()
        .map(|s: &MirStatic| (s.name.clone(), s.ty.clone()))
        .collect();

    for func in &mut mir.functions {
        lower_function_traps(func, &static_map, &struct_map);
    }
}

fn int_type_info(ty: &Type) -> Option<(u32, bool, Option<i64>)> {
    match ty {
        Type::I8 => Some((8, true, Some(i8::MIN as i64))),
        Type::U8 => Some((8, false, None)),
        Type::I16 => Some((16, true, Some(i16::MIN as i64))),
        Type::U16 => Some((16, false, None)),
        Type::I32 => Some((32, true, Some(i32::MIN as i64))),
        Type::U32 => Some((32, false, None)),
        Type::I64 => Some((64, true, Some(i64::MIN))),
        Type::U64 => Some((64, false, None)),
        _ => None,
    }
}

fn resolve_place_type(
    place: &Place,
    locals: &[LocalDecl],
    statics: &HashMap<String, Type>,
    structs: &HashMap<String, StructInfo>,
) -> Option<Type> {
    match place {
        Place::Local(lid) => locals.get(*lid).map(|l| l.ty.clone()),
        Place::Static(name) => statics.get(name).cloned(),
        Place::Deref(lid) => match locals.get(*lid).map(|l| &l.ty) {
            Some(Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner)) => {
                Some((**inner).clone())
            }
            _ => None,
        },
        Place::Field {
            struct_name, field, ..
        } => structs.get(struct_name).and_then(|s| {
            s.fields
                .iter()
                .find(|(fname, _)| fname == field)
                .map(|(_, fty)| fty.clone())
        }),
        Place::Index { base, .. } => {
            let base_ty = resolve_place_type(base, locals, statics, structs)?;
            match base_ty {
                Type::Array { elem, .. } | Type::Slice(elem) => Some(*elem),
                Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                    match *inner {
                        Type::Array { elem, .. } | Type::Slice(elem) => Some(*elem),
                        other => Some(other),
                    }
                }
                _ => None,
            }
        }
    }
}

fn resolve_operand_type(
    op: &Operand,
    locals: &[LocalDecl],
    statics: &HashMap<String, Type>,
    structs: &HashMap<String, StructInfo>,
) -> Option<Type> {
    match op {
        Operand::ConstInt(_, ty) | Operand::ConstFloat(_, ty) => Some(ty.clone()),
        Operand::ConstBool(_) => Some(Type::Bool),
        Operand::Unit => Some(Type::Unit),
        Operand::Move(lid) => locals.get(*lid).map(|l| l.ty.clone()),
        Operand::Copy(place) => resolve_place_type(place, locals, statics, structs),
        _ => None,
    }
}

fn alloc_temp(func: &mut MirFunction, prefix: &str, ty: Type) -> LocalId {
    let id = func.locals.len();
    func.locals.push(LocalDecl {
        id,
        name: format!("{}_{}", prefix, id),
        ty,
        alias: AliasMeta::default(),
    });
    id
}

fn append_empty_block(func: &mut MirFunction, terminator: Terminator) -> BlockId {
    let id = func.blocks.len();
    func.blocks.push(BasicBlock {
        id,
        stmts: Vec::new(),
        terminator,
        is_loop_header: false,
        loop_latch_target: None,
    });
    id
}

fn materialize_reusable_int(
    func: &mut MirFunction,
    cur_bb: BlockId,
    op: Operand,
    ty: &Type,
    prefix: &str,
) -> Operand {
    match op {
        Operand::ConstInt(_, _) => op,
        Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
            Operand::Copy(Place::Local(lid))
        }
        other => {
            let tmp = alloc_temp(func, prefix, ty.clone());
            func.blocks[cur_bb]
                .stmts
                .push(MirStmt::Assign(Place::Local(tmp), Rvalue::Use(other)));
            Operand::Copy(Place::Local(tmp))
        }
    }
}

fn lower_function_traps(
    func: &mut MirFunction,
    statics: &HashMap<String, Type>,
    structs: &HashMap<String, StructInfo>,
) {
    let orig_block_count = func.blocks.len();
    let mut trap_bb: Option<BlockId> = None;

    for bb_idx in 0..orig_block_count {
        let needs_lowering = func.blocks[bb_idx].stmts.iter().any(|stmt| {
            matches!(
                stmt,
                MirStmt::Assign(
                    _,
                    Rvalue::Binary(
                        BinaryOp::Div | BinaryOp::Rem | BinaryOp::Shl | BinaryOp::Shr,
                        _,
                        _
                    )
                )
            )
        });
        if !needs_lowering {
            continue;
        }

        let old_stmts = std::mem::take(&mut func.blocks[bb_idx].stmts);
        let old_term =
            std::mem::replace(&mut func.blocks[bb_idx].terminator, Terminator::Trap);
        let old_latch = func.blocks[bb_idx].loop_latch_target.take();

        let mut cur_bb = bb_idx;

        for stmt in old_stmts {
            match stmt {
                MirStmt::Assign(place, Rvalue::Binary(op @ (BinaryOp::Div | BinaryOp::Rem), lhs, rhs)) => {
                    let ty = resolve_operand_type(&lhs, &func.locals, statics, structs)
                        .or_else(|| resolve_operand_type(&rhs, &func.locals, statics, structs))
                        .or_else(|| resolve_place_type(&place, &func.locals, statics, structs));

                    if let Some((ty, (_, is_signed, signed_min))) =
                        ty.and_then(|t| int_type_info(&t).map(|info| (t, info)))
                    {
                        let trap_id = *trap_bb.get_or_insert_with(|| {
                            append_empty_block(func, Terminator::Trap)
                        });

                        let lhs_safe =
                            materialize_reusable_int(func, cur_bb, lhs, &ty, "_div_lhs");
                        let rhs_safe =
                            materialize_reusable_int(func, cur_bb, rhs, &ty, "_div_rhs");

                        // Guard 1: divisor == 0 -> trap
                        let is_zero = alloc_temp(func, "_div_zero", Type::Bool);
                        func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                            Place::Local(is_zero),
                            Rvalue::Binary(
                                BinaryOp::Eq,
                                rhs_safe.clone(),
                                Operand::ConstInt(0, ty.clone()),
                            ),
                        ));
                        let after_zero_bb = append_empty_block(func, Terminator::Trap);
                        func.blocks[cur_bb].terminator = Terminator::Branch {
                            cond: Operand::Copy(Place::Local(is_zero)),
                            then_bb: trap_id,
                            else_bb: after_zero_bb,
                        };
                        cur_bb = after_zero_bb;

                        // Guard 2 (signed only): lhs == INT_MIN && rhs == -1 -> trap
                        if is_signed {
                            let min_val = signed_min.expect("signed integer has minimum value");
                            let is_min = alloc_temp(func, "_div_min", Type::Bool);
                            let is_neg1 = alloc_temp(func, "_div_neg1", Type::Bool);
                            let is_ovf = alloc_temp(func, "_div_ovf", Type::Bool);

                            func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                                Place::Local(is_min),
                                Rvalue::Binary(
                                    BinaryOp::Eq,
                                    lhs_safe.clone(),
                                    Operand::ConstInt(min_val, ty.clone()),
                                ),
                            ));
                            func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                                Place::Local(is_neg1),
                                Rvalue::Binary(
                                    BinaryOp::Eq,
                                    rhs_safe.clone(),
                                    Operand::ConstInt(-1, ty.clone()),
                                ),
                            ));
                            func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                                Place::Local(is_ovf),
                                Rvalue::Binary(
                                    BinaryOp::And,
                                    Operand::Copy(Place::Local(is_min)),
                                    Operand::Copy(Place::Local(is_neg1)),
                                ),
                            ));

                            let div_bb = append_empty_block(func, Terminator::Trap);
                            func.blocks[cur_bb].terminator = Terminator::Branch {
                                cond: Operand::Copy(Place::Local(is_ovf)),
                                then_bb: trap_id,
                                else_bb: div_bb,
                            };
                            cur_bb = div_bb;
                        }

                        func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                            place,
                            Rvalue::Binary(op, lhs_safe, rhs_safe),
                        ));
                    } else {
                        func.blocks[cur_bb]
                            .stmts
                            .push(MirStmt::Assign(place, Rvalue::Binary(op, lhs, rhs)));
                    }
                }
                MirStmt::Assign(place, Rvalue::Binary(op @ (BinaryOp::Shl | BinaryOp::Shr), lhs, rhs)) => {
                    let lhs_ty = resolve_operand_type(&lhs, &func.locals, statics, structs)
                        .or_else(|| resolve_place_type(&place, &func.locals, statics, structs));

                    if let Some((lhs_ty, (bit_width, _, _))) =
                        lhs_ty.and_then(|t| int_type_info(&t).map(|info| (t, info)))
                    {
                        let rhs_ty = resolve_operand_type(&rhs, &func.locals, statics, structs)
                            .unwrap_or(lhs_ty);
                        let mask = (bit_width - 1) as i64;
                        let masked = alloc_temp(func, "_sh_mask", rhs_ty.clone());
                        func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                            Place::Local(masked),
                            Rvalue::Binary(
                                BinaryOp::BitAnd,
                                rhs,
                                Operand::ConstInt(mask, rhs_ty),
                            ),
                        ));
                        func.blocks[cur_bb].stmts.push(MirStmt::Assign(
                            place,
                            Rvalue::Binary(op, lhs, Operand::Copy(Place::Local(masked))),
                        ));
                    } else {
                        func.blocks[cur_bb]
                            .stmts
                            .push(MirStmt::Assign(place, Rvalue::Binary(op, lhs, rhs)));
                    }
                }
                other => {
                    func.blocks[cur_bb].stmts.push(other);
                }
            }
        }

        func.blocks[cur_bb].terminator = old_term;
        func.blocks[cur_bb].loop_latch_target = old_latch;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::opt::{optimize_mir_with_config, MirOptConfig};

    fn make_local(id: LocalId, name: &str, ty: Type) -> LocalDecl {
        LocalDecl {
            id,
            name: name.to_string(),
            ty,
            alias: AliasMeta::default(),
        }
    }

    #[test]
    fn constant_safe_div_guards_fold_away_under_optimizer() {
        let mut mir = MirProgram {
            structs: vec![],
            layouts: HashMap::new(),
            extern_fns: vec![],
            statics: vec![],
            functions: vec![MirFunction {
                name: "div_by_const".into(),
                params: vec![0],
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![
                    make_local(0, "x", Type::I64),
                    make_local(1, "res", Type::I64),
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(1),
                        Rvalue::Binary(
                            BinaryOp::Div,
                            Operand::Copy(Place::Local(0)),
                            Operand::ConstInt(2, Type::I64),
                        ),
                    )],
                    terminator: Terminator::Return(Some(Operand::Copy(Place::Local(1)))),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            }],
        };

        lower_arithmetic_traps(&mut mir);

        // Before optimization: two guard branches to Trap block exist.
        let branches_before = mir.functions[0]
            .blocks
            .iter()
            .filter(|b| matches!(b.terminator, Terminator::Branch { .. }))
            .count();
        assert_eq!(branches_before, 2);

        optimize_mir_with_config(
            &mut mir,
            MirOptConfig {
                opt_level: 2,
                overflow_checks: false,
            },
        );

        // After optimization: constant divisor 2 is neither 0 nor -1, so both guard branches fold to Goto.
        let branches_after = mir.functions[0]
            .blocks
            .iter()
            .filter(|b| matches!(b.terminator, Terminator::Branch { .. }))
            .count();
        assert_eq!(
            branches_after, 0,
            "provably safe constant-divisor guards should fold away"
        );
    }

    #[test]
    fn block_splitting_preserves_ids_and_loop_metadata() {
        let mut mir = MirProgram {
            structs: vec![],
            layouts: HashMap::new(),
            extern_fns: vec![],
            statics: vec![],
            functions: vec![MirFunction {
                name: "loop_div".into(),
                params: vec![0, 1],
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![
                    make_local(0, "a", Type::I64),
                    make_local(1, "b", Type::I64),
                    make_local(2, "q", Type::I64),
                ],
                blocks: vec![BasicBlock {
                    id: 0,
                    stmts: vec![MirStmt::Assign(
                        Place::Local(2),
                        Rvalue::Binary(
                            BinaryOp::Div,
                            Operand::Copy(Place::Local(0)),
                            Operand::Copy(Place::Local(1)),
                        ),
                    )],
                    terminator: Terminator::Goto(0),
                    is_loop_header: true,
                    loop_latch_target: Some(0),
                }],
            }],
        };

        lower_arithmetic_traps(&mut mir);

        let f = &mir.functions[0];
        // Every block id must equal its index.
        for (idx, bb) in f.blocks.iter().enumerate() {
            assert_eq!(bb.id, idx);
        }
        // Original header stays loop header without latch target.
        assert!(f.blocks[0].is_loop_header);
        assert_eq!(f.blocks[0].loop_latch_target, None);

        // Exactly one block has loop_latch_target == Some(0), and it carries the back-edge Goto(0).
        let latches: Vec<&BasicBlock> = f
            .blocks
            .iter()
            .filter(|b| b.loop_latch_target == Some(0))
            .collect();
        assert_eq!(latches.len(), 1);
        assert!(!latches[0].is_loop_header);
        assert!(matches!(latches[0].terminator, Terminator::Goto(0)));
    }
}
