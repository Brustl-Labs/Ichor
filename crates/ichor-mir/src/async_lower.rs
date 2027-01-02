//! Stackless `async fn` -> compile-time-sized state machine MIR lowering.
//!
//! Transforms every `async fn foo(params...) -> T` into:
//!   1. `struct __AsyncFrame_foo { __state: i64, [__result: T], __l0: ..., ... }`
//!      whose exact size and alignment are computed at compile time (zero per-task OS stack).
//!   2. Constructor `fn foo(params...) -> __AsyncFrame_foo` initializing `__state = 0`
//!      and storing parameters into the frame.
//!   3. Poll function `fn __poll_foo(frame: &mut __AsyncFrame_foo) -> i64`
//!      returning `0` (`Pending`) on suspension points (`await yield_now()` or
//!      pending nested `await sub_async(...)`) and `1` (`Ready`) on completion.

use std::collections::{HashMap, HashSet};

use ichor_ast::{BinaryOp, StructAttrs};
use ichor_typeck::{StructInfo, Type, TypedProgram};

use crate::{
    compute_struct_layouts, AliasMeta, BasicBlock, BlockId, LocalDecl, LocalId, MirFunction,
    MirStmt, Operand, Place, Rvalue, SimdOp, StructLayout, Terminator,
};

pub const AWAIT_YIELD_MARKER: &str = "__ichor_await_yield";
pub const AWAIT_FRAME_PREFIX: &str = "__ichor_await_frame_";
pub const AWAIT_CUSTOM_PREFIX: &str = "__ichor_await_custom_";
pub const ASYNC_FRAME_SIZE_PREFIX: &str = "__ichor_async_frame_size_";

pub fn lower_async_functions(
    structs: &mut Vec<StructInfo>,
    layouts: &mut HashMap<String, StructLayout>,
    functions: &mut Vec<MirFunction>,
    typed: &TypedProgram,
    specialized_origins: &HashMap<String, String>,
) {
    let async_names: HashSet<String> = typed
        .functions
        .values()
        .filter(|sig| sig.is_async)
        .map(|sig| sig.name.clone())
        .collect();

    if async_names.is_empty() {
        return;
    }

    // Replace any synthetic `__AsyncFrame_<fn>` definitions registered during type checking
    // with the exact MIR-lowered state machine frame structs.
    structs.retain(|s| {
        s.name
            .strip_prefix("__AsyncFrame_")
            .map(|fn_name| !async_names.contains(fn_name))
            .unwrap_or(true)
    });

    let mut new_functions: Vec<MirFunction> = Vec::with_capacity(functions.len() + async_names.len());

    for func in functions.drain(..) {
        let orig_name = specialized_origins
            .get(&func.name)
            .map(String::as_str)
            .unwrap_or(&func.name);
        if async_names.contains(orig_name) {
            let (frame_struct, ctor_fn, poll_fn) =
                transform_async_fn(func, typed, specialized_origins);
            structs.push(frame_struct);
            new_functions.push(ctor_fn);
            new_functions.push(poll_fn);
        } else {
            new_functions.push(func);
        }
    }

    structs.sort_by(|a, b| a.name.cmp(&b.name));
    *layouts = compute_struct_layouts(structs);

    // Resolve all `__ichor_async_frame_size_<fn>` calls to compile-time byte size constants.
    for func in &mut new_functions {
        for bb in &mut func.blocks {
            for stmt in &mut bb.stmts {
                if let MirStmt::Call {
                    dest: Some(dest_lid),
                    callee,
                    ..
                } = stmt
                {
                    if let Some(target_fn) = callee.strip_prefix(ASYNC_FRAME_SIZE_PREFIX) {
                        let frame_name = format!("__AsyncFrame_{}", target_fn);
                        let sz = layouts.get(&frame_name).map(|l| l.size as i64).unwrap_or(0);
                        *stmt = MirStmt::Assign(
                            Place::Local(*dest_lid),
                            Rvalue::Use(Operand::ConstInt(sz, Type::I64)),
                        );
                    }
                }
            }
        }
    }

    *functions = new_functions;
}

fn transform_async_fn(
    orig: MirFunction,
    typed: &TypedProgram,
    specialized_origins: &HashMap<String, String>,
) -> (StructInfo, MirFunction, MirFunction) {
    let fn_name = orig.name.clone();
    let frame_name = format!("__AsyncFrame_{}", fn_name);
    let frame_ty = Type::Struct(frame_name.clone());
    let has_result = orig.return_type != Type::Unit;

    // 1. Collect all frame fields: __state, optional __result, and every non-Unit local from orig.
    let mut frame_fields: Vec<(String, Type)> = Vec::new();
    frame_fields.push(("__state".to_string(), Type::I64));
    if has_result {
        frame_fields.push(("__result".to_string(), orig.return_type.clone()));
    }
    let mut local_is_unit: Vec<bool> = Vec::with_capacity(orig.locals.len());
    for l in &orig.locals {
        if l.ty == Type::Unit {
            local_is_unit.push(true);
        } else {
            local_is_unit.push(false);
            frame_fields.push((format!("__l{}", l.id), l.ty.clone()));
        }
    }

    // 2. Build constructor `fn <fn_name>(params...) -> __AsyncFrame_<fn_name>`
    let mut ctor_locals: Vec<LocalDecl> = Vec::new();
    let mut ctor_params: Vec<LocalId> = Vec::new();
    for &pid in &orig.params {
        let orig_decl = &orig.locals[pid];
        let new_id = ctor_locals.len();
        ctor_locals.push(LocalDecl {
            id: new_id,
            name: orig_decl.name.clone(),
            ty: orig_decl.ty.clone(),
            alias: orig_decl.alias,
        });
        ctor_params.push(new_id);
    }
    let frame_local_id = ctor_locals.len();
    ctor_locals.push(LocalDecl {
        id: frame_local_id,
        name: "__frame".to_string(),
        ty: frame_ty.clone(),
        alias: AliasMeta::default(),
    });
    let mut ctor_stmts: Vec<MirStmt> = Vec::new();
    ctor_stmts.push(MirStmt::Assign(
        Place::Field {
            base: Box::new(Place::Local(frame_local_id)),
            struct_name: frame_name.clone(),
            field: "__state".to_string(),
            through_ptr: false,
        },
        Rvalue::Use(Operand::ConstInt(0, Type::I64)),
    ));
    for (i, &orig_pid) in orig.params.iter().enumerate() {
        if !local_is_unit[orig_pid] {
            let ctor_pid = ctor_params[i];
            ctor_stmts.push(MirStmt::Assign(
                Place::Field {
                    base: Box::new(Place::Local(frame_local_id)),
                    struct_name: frame_name.clone(),
                    field: format!("__l{}", orig_pid),
                    through_ptr: false,
                },
                Rvalue::Use(Operand::Copy(Place::Local(ctor_pid))),
            ));
        }
    }
    let ctor_fn = MirFunction {
        name: fn_name.clone(),
        params: ctor_params,
        return_type: frame_ty.clone(),
        multiversion: orig.multiversion.clone(),
        fast_math: orig.fast_math,
        locals: ctor_locals,
        blocks: vec![BasicBlock {
            id: 0,
            stmts: ctor_stmts,
            terminator: Terminator::Return(Some(Operand::Move(frame_local_id))),
            is_loop_header: false,
            loop_latch_target: None,
        }],
    };

    // 3. Build poll function `fn __poll_<fn_name>(frame: &mut __AsyncFrame_<fn_name>, waker: u64) -> i64`
    let mut poll_locals: Vec<LocalDecl> = vec![
        LocalDecl {
            id: 0,
            name: "__frame".to_string(),
            ty: Type::Ref {
                mutable: true,
                inner: Box::new(frame_ty.clone()),
            },
            alias: AliasMeta {
                noalias: true,
                readonly: false,
                nonnull: true,
                dereferenceable_bytes: None,
                is_owned_heap: false,
            },
        },
        LocalDecl {
            id: 1,
            name: "__waker".to_string(),
            ty: Type::U64,
            alias: AliasMeta::default(),
        },
    ];

    let frame_field = |fname: &str| -> Place {
        Place::Field {
            base: Box::new(Place::Local(0)),
            struct_name: frame_name.clone(),
            field: fname.to_string(),
            through_ptr: true,
        }
    };

    let alloc_poll_temp = |poll_locals: &mut Vec<LocalDecl>, ty: Type| -> LocalId {
        let id = poll_locals.len();
        poll_locals.push(LocalDecl {
            id,
            name: format!("_pt{}", id),
            ty,
            alias: AliasMeta::default(),
        });
        id
    };

    // We reserve block 0 for the entry state dispatch; original blocks are shifted by +1.
    let orig_block_count = orig.blocks.len();
    let mut poll_blocks: Vec<BasicBlock> = Vec::with_capacity(orig_block_count + 8);
    // Placeholder dispatch block at index 0
    poll_blocks.push(BasicBlock {
        id: 0,
        stmts: Vec::new(),
        terminator: Terminator::Goto(1),
        is_loop_header: false,
        loop_latch_target: None,
    });
    for (i, orig_block) in orig.blocks.iter().enumerate() {
        poll_blocks.push(BasicBlock {
            id: i + 1,
            stmts: Vec::new(),
            terminator: Terminator::Unreachable,
            is_loop_header: orig_block.is_loop_header,
            loop_latch_target: orig_block.loop_latch_target.map(|t| t + 1),
        });
    }

    // Track (state_id, resume_bb) for every suspension point
    let mut resume_targets: Vec<(i64, BlockId)> = Vec::new();
    let mut next_state_id: i64 = 1;

    // Helper to rewrite a Place from orig locals into frame->field
    fn rewrite_place(
        place: &Place,
        frame_name: &str,
        orig_locals: &[LocalDecl],
        local_is_unit: &[bool],
        poll_locals: &mut Vec<LocalDecl>,
        out_stmts: &mut Vec<MirStmt>,
    ) -> Place {
        match place {
            Place::Static(name) => Place::Static(name.clone()),
            Place::Local(lid) => {
                if local_is_unit[*lid] {
                    let tmp = poll_locals.len();
                    poll_locals.push(LocalDecl {
                        id: tmp,
                        name: format!("_pu{}", tmp),
                        ty: Type::Unit,
                        alias: AliasMeta::default(),
                    });
                    Place::Local(tmp)
                } else {
                    Place::Field {
                        base: Box::new(Place::Local(0)),
                        struct_name: frame_name.to_string(),
                        field: format!("__l{}", lid),
                        through_ptr: true,
                    }
                }
            }
            Place::Deref(lid) => {
                let ptr_ty = orig_locals[*lid].ty.clone();
                let tmp = poll_locals.len();
                poll_locals.push(LocalDecl {
                    id: tmp,
                    name: format!("_pd{}", tmp),
                    ty: ptr_ty,
                    alias: AliasMeta::default(),
                });
                out_stmts.push(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Use(Operand::Copy(Place::Field {
                        base: Box::new(Place::Local(0)),
                        struct_name: frame_name.to_string(),
                        field: format!("__l{}", lid),
                        through_ptr: true,
                    })),
                ));
                Place::Deref(tmp)
            }
            Place::Field {
                base,
                struct_name,
                field,
                through_ptr,
            } => {
                let new_base = rewrite_place(
                    base,
                    frame_name,
                    orig_locals,
                    local_is_unit,
                    poll_locals,
                    out_stmts,
                );
                Place::Field {
                    base: Box::new(new_base),
                    struct_name: struct_name.clone(),
                    field: field.clone(),
                    through_ptr: *through_ptr,
                }
            }
            Place::Index {
                base,
                index,
                through_ptr,
                array_len,
            } => {
                let new_base = rewrite_place(
                    base,
                    frame_name,
                    orig_locals,
                    local_is_unit,
                    poll_locals,
                    out_stmts,
                );
                let new_idx = rewrite_operand(
                    index,
                    frame_name,
                    orig_locals,
                    local_is_unit,
                    poll_locals,
                    out_stmts,
                );
                Place::Index {
                    base: Box::new(new_base),
                    index: Box::new(new_idx),
                    through_ptr: *through_ptr,
                    array_len: *array_len,
                }
            }
        }
    }

    fn rewrite_operand(
        op: &Operand,
        frame_name: &str,
        orig_locals: &[LocalDecl],
        local_is_unit: &[bool],
        poll_locals: &mut Vec<LocalDecl>,
        out_stmts: &mut Vec<MirStmt>,
    ) -> Operand {
        match op {
            Operand::Copy(p) => Operand::Copy(rewrite_place(
                p,
                frame_name,
                orig_locals,
                local_is_unit,
                poll_locals,
                out_stmts,
            )),
            Operand::Move(lid) => {
                if local_is_unit[*lid] {
                    Operand::Unit
                } else {
                    Operand::Copy(Place::Field {
                        base: Box::new(Place::Local(0)),
                        struct_name: frame_name.to_string(),
                        field: format!("__l{}", lid),
                        through_ptr: true,
                    })
                }
            }
            other => other.clone(),
        }
    }

    fn rewrite_simd_op(
        sop: &SimdOp,
        frame_name: &str,
        orig_locals: &[LocalDecl],
        local_is_unit: &[bool],
        poll_locals: &mut Vec<LocalDecl>,
        out_stmts: &mut Vec<MirStmt>,
    ) -> SimdOp {
        let mut rw = |op: &Operand| {
            rewrite_operand(
                op,
                frame_name,
                orig_locals,
                local_is_unit,
                poll_locals,
                out_stmts,
            )
        };
        match sop {
            SimdOp::Splat { value, vec_ty } => SimdOp::Splat {
                value: rw(value),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::FromArray { array, vec_ty } => SimdOp::FromArray {
                array: rw(array),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::ToArray { vector, vec_ty } => SimdOp::ToArray {
                vector: rw(vector),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Extract {
                vector,
                lane,
                vec_ty,
            } => SimdOp::Extract {
                vector: rw(vector),
                lane: rw(lane),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Insert {
                vector,
                lane,
                value,
                vec_ty,
            } => SimdOp::Insert {
                vector: rw(vector),
                lane: rw(lane),
                value: rw(value),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Fma { a, b, c, vec_ty } => SimdOp::Fma {
                a: rw(a),
                b: rw(b),
                c: rw(c),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Cmp {
                op,
                lhs,
                rhs,
                vec_ty,
            } => SimdOp::Cmp {
                op: *op,
                lhs: rw(lhs),
                rhs: rw(rhs),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Select {
                mask,
                on_true,
                on_false,
                vec_ty,
            } => SimdOp::Select {
                mask: rw(mask),
                on_true: rw(on_true),
                on_false: rw(on_false),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::MaskAny { mask, lanes } => SimdOp::MaskAny {
                mask: rw(mask),
                lanes: *lanes,
            },
            SimdOp::MaskAll { mask, lanes } => SimdOp::MaskAll {
                mask: rw(mask),
                lanes: *lanes,
            },
            SimdOp::MaskBitmask { mask, lanes } => SimdOp::MaskBitmask {
                mask: rw(mask),
                lanes: *lanes,
            },
            SimdOp::Reduce { op, vector, vec_ty } => SimdOp::Reduce {
                op: *op,
                vector: rw(vector),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Shuffle {
                a,
                b,
                indices,
                vec_ty,
            } => SimdOp::Shuffle {
                a: rw(a),
                b: rw(b),
                indices: indices.clone(),
                vec_ty: vec_ty.clone(),
            },
            SimdOp::Load {
                base_ptr,
                offset,
                arr_len,
                vec_ty,
            } => SimdOp::Load {
                base_ptr: rw(base_ptr),
                offset: rw(offset),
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
                base_ptr: rw(base_ptr),
                offset: rw(offset),
                mask: rw(mask),
                default: rw(default),
                arr_len: *arr_len,
                vec_ty: vec_ty.clone(),
            },
            SimdOp::CpuFeature(feature) => SimdOp::CpuFeature(feature.clone()),
        }
    }

    // Rewrite each original basic block, splitting at suspension points.
    for orig_bb in &orig.blocks {
        let mut cur_bb_id = orig_bb.id + 1;

        for stmt in &orig_bb.stmts {
            match stmt {
                MirStmt::Call {
                    dest,
                    callee,
                    args,
                } if callee == AWAIT_YIELD_MARKER => {
                    let _ = (dest, args);
                    let state_id = next_state_id;
                    next_state_id += 1;

                    let resume_bb = poll_blocks.len();
                    poll_blocks.push(BasicBlock {
                        id: resume_bb,
                        stmts: Vec::new(),
                        terminator: Terminator::Unreachable,
                        is_loop_header: false,
                        loop_latch_target: None,
                    });
                    resume_targets.push((state_id, resume_bb));

                    // Current block sets frame->__state = state_id, wakes waker for cooperative reschedule, and returns 0 (Pending)
                    poll_blocks[cur_bb_id].stmts.push(MirStmt::Assign(
                        frame_field("__state"),
                        Rvalue::Use(Operand::ConstInt(state_id, Type::I64)),
                    ));
                    poll_blocks[cur_bb_id].stmts.push(MirStmt::Call {
                        dest: None,
                        callee: "task_rt_waker_wake".to_string(),
                        args: vec![Operand::Copy(Place::Local(1))],
                    });
                    poll_blocks[cur_bb_id].terminator =
                        Terminator::Return(Some(Operand::ConstInt(0, Type::I64)));

                    cur_bb_id = resume_bb;
                }
                MirStmt::Call {
                    dest,
                    callee,
                    args,
                } if callee.starts_with(AWAIT_FRAME_PREFIX)
                    || callee.starts_with(AWAIT_CUSTOM_PREFIX) =>
                {
                    let (sub_fn, sub_frame_name, sub_out_ty) =
                        if let Some(sf) = callee.strip_prefix(AWAIT_FRAME_PREFIX) {
                            let orig_sf = specialized_origins
                                .get(sf)
                                .map(String::as_str)
                                .unwrap_or(sf);
                            let out_ty = typed
                                .functions
                                .get(orig_sf)
                                .map(|s| s.return_type.clone())
                                .unwrap_or(Type::Unit);
                            (sf.to_string(), format!("__AsyncFrame_{}", sf), out_ty)
                        } else {
                            let sn = &callee[AWAIT_CUSTOM_PREFIX.len()..];
                            let out_ty = typed
                                .structs
                                .get(sn)
                                .and_then(|st| {
                                    st.fields
                                        .iter()
                                        .find(|(fname, _)| fname == "__result")
                                        .map(|(_, fty)| fty.clone())
                                })
                                .unwrap_or(Type::Unit);
                            (sn.to_string(), sn.to_string(), out_ty)
                        };
                    let sub_frame_ty = Type::Struct(sub_frame_name.clone());

                    let state_id = next_state_id;
                    next_state_id += 1;
                    let sub_field_name = format!("__sub_{}", state_id);
                    frame_fields.push((sub_field_name.clone(), sub_frame_ty.clone()));

                    // Store sub-future argument into frame->__sub_<k>
                    let mut pre_stmts = Vec::new();
                    let sub_arg = rewrite_operand(
                        &args[0],
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut pre_stmts,
                    );
                    poll_blocks[cur_bb_id].stmts.extend(pre_stmts);
                    poll_blocks[cur_bb_id].stmts.push(MirStmt::Assign(
                        frame_field(&sub_field_name),
                        Rvalue::Use(sub_arg),
                    ));
                    poll_blocks[cur_bb_id].stmts.push(MirStmt::Assign(
                        frame_field("__state"),
                        Rvalue::Use(Operand::ConstInt(state_id, Type::I64)),
                    ));

                    let poll_sub_bb = poll_blocks.len();
                    let pending_bb = poll_sub_bb + 1;
                    let check_cancel_bb = poll_sub_bb + 2;
                    let cancelled_bb = poll_sub_bb + 3;
                    let ready_bb = poll_sub_bb + 4;

                    poll_blocks[cur_bb_id].terminator = Terminator::Goto(poll_sub_bb);

                    // poll_sub_bb: call __poll_<sub_fn>(&mut frame->__sub_<k>, waker)
                    let sub_ref_tmp = alloc_poll_temp(
                        &mut poll_locals,
                        Type::Ref {
                            mutable: true,
                            inner: Box::new(sub_frame_ty),
                        },
                    );
                    let poll_res_tmp = alloc_poll_temp(&mut poll_locals, Type::I64);
                    let is_pending_tmp = alloc_poll_temp(&mut poll_locals, Type::Bool);
                    let is_cancelled_tmp = alloc_poll_temp(&mut poll_locals, Type::Bool);

                    let poll_sub_stmts = vec![
                        MirStmt::Assign(
                            Place::Local(sub_ref_tmp),
                            Rvalue::Ref {
                                mutable: true,
                                place: frame_field(&sub_field_name),
                            },
                        ),
                        MirStmt::Call {
                            dest: Some(poll_res_tmp),
                            callee: format!("__poll_{}", sub_fn),
                            args: vec![
                                Operand::Copy(Place::Local(sub_ref_tmp)),
                                Operand::Copy(Place::Local(1)),
                            ],
                        },
                        MirStmt::Assign(
                            Place::Local(is_pending_tmp),
                            Rvalue::Binary(
                                BinaryOp::Eq,
                                Operand::Copy(Place::Local(poll_res_tmp)),
                                Operand::ConstInt(0, Type::I64),
                            ),
                        ),
                    ];
                    poll_blocks.push(BasicBlock {
                        id: poll_sub_bb,
                        stmts: poll_sub_stmts,
                        terminator: Terminator::Branch {
                            cond: Operand::Copy(Place::Local(is_pending_tmp)),
                            then_bb: pending_bb,
                            else_bb: check_cancel_bb,
                        },
                        is_loop_header: false,
                        loop_latch_target: None,
                    });

                    // pending_bb: return 0 (Pending)
                    poll_blocks.push(BasicBlock {
                        id: pending_bb,
                        stmts: Vec::new(),
                        terminator: Terminator::Return(Some(Operand::ConstInt(0, Type::I64))),
                        is_loop_header: false,
                        loop_latch_target: None,
                    });

                    // check_cancel_bb: if poll_res == 2 -> cancelled_bb else ready_bb
                    poll_blocks.push(BasicBlock {
                        id: check_cancel_bb,
                        stmts: vec![MirStmt::Assign(
                            Place::Local(is_cancelled_tmp),
                            Rvalue::Binary(
                                BinaryOp::Eq,
                                Operand::Copy(Place::Local(poll_res_tmp)),
                                Operand::ConstInt(2, Type::I64),
                            ),
                        )],
                        terminator: Terminator::Branch {
                            cond: Operand::Copy(Place::Local(is_cancelled_tmp)),
                            then_bb: cancelled_bb,
                            else_bb: ready_bb,
                        },
                        is_loop_header: false,
                        loop_latch_target: None,
                    });

                    // cancelled_bb: mark frame done (-1) and propagate 2 (Cancelled)
                    poll_blocks.push(BasicBlock {
                        id: cancelled_bb,
                        stmts: vec![MirStmt::Assign(
                            frame_field("__state"),
                            Rvalue::Use(Operand::ConstInt(-1, Type::I64)),
                        )],
                        terminator: Terminator::Return(Some(Operand::ConstInt(2, Type::I64))),
                        is_loop_header: false,
                        loop_latch_target: None,
                    });

                    // ready_bb: extract __result if non-Unit
                    let mut ready_stmts = Vec::new();
                    if let Some(dest_lid) = dest {
                        if !local_is_unit[*dest_lid] && sub_out_ty != Type::Unit {
                            ready_stmts.push(MirStmt::Assign(
                                frame_field(&format!("__l{}", dest_lid)),
                                Rvalue::Use(Operand::Copy(Place::Field {
                                    base: Box::new(frame_field(&sub_field_name)),
                                    struct_name: sub_frame_name,
                                    field: "__result".to_string(),
                                    through_ptr: false,
                                })),
                            ));
                        }
                    }
                    poll_blocks.push(BasicBlock {
                        id: ready_bb,
                        stmts: ready_stmts,
                        terminator: Terminator::Unreachable,
                        is_loop_header: false,
                        loop_latch_target: None,
                    });

                    resume_targets.push((state_id, poll_sub_bb));
                    cur_bb_id = ready_bb;
                }
                MirStmt::Assign(place, rvalue) => {
                    let mut out_stmts = Vec::new();
                    let new_place = rewrite_place(
                        place,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut out_stmts,
                    );
                    let new_rv = match rvalue {
                        Rvalue::Use(op) => Rvalue::Use(rewrite_operand(
                            op,
                            &frame_name,
                            &orig.locals,
                            &local_is_unit,
                            &mut poll_locals,
                            &mut out_stmts,
                        )),
                        Rvalue::Unary(op, inner) => Rvalue::Unary(
                            *op,
                            rewrite_operand(
                                inner,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                        ),
                        Rvalue::Binary(op, l, r) => Rvalue::Binary(
                            *op,
                            rewrite_operand(
                                l,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                            rewrite_operand(
                                r,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                        ),
                        Rvalue::Ref { mutable, place: rp } => Rvalue::Ref {
                            mutable: *mutable,
                            place: rewrite_place(
                                rp,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                        },
                        Rvalue::BoxNew { value, inner_ty } => Rvalue::BoxNew {
                            value: rewrite_operand(
                                value,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                            inner_ty: inner_ty.clone(),
                        },
                        Rvalue::StructInit { name, fields } => Rvalue::StructInit {
                            name: name.clone(),
                            fields: fields
                                .iter()
                                .map(|(fnm, op)| {
                                    (
                                        fnm.clone(),
                                        rewrite_operand(
                                            op,
                                            &frame_name,
                                            &orig.locals,
                                            &local_is_unit,
                                            &mut poll_locals,
                                            &mut out_stmts,
                                        ),
                                    )
                                })
                                .collect(),
                        },
                        Rvalue::ArrayInit { elem_ty, elems } => Rvalue::ArrayInit {
                            elem_ty: elem_ty.clone(),
                            elems: elems
                                .iter()
                                .map(|op| {
                                    rewrite_operand(
                                        op,
                                        &frame_name,
                                        &orig.locals,
                                        &local_is_unit,
                                        &mut poll_locals,
                                        &mut out_stmts,
                                    )
                                })
                                .collect(),
                        },
                        Rvalue::ArrayRepeat {
                            value,
                            len,
                            elem_ty,
                        } => Rvalue::ArrayRepeat {
                            value: rewrite_operand(
                                value,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                            len: *len,
                            elem_ty: elem_ty.clone(),
                        },
                        Rvalue::Cast(op, t) => Rvalue::Cast(
                            rewrite_operand(
                                op,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            ),
                            t.clone(),
                        ),
                        Rvalue::SimdOp(s) => Rvalue::SimdOp(Box::new(rewrite_simd_op(
                            s,
                            &frame_name,
                            &orig.locals,
                            &local_is_unit,
                            &mut poll_locals,
                            &mut out_stmts,
                        ))),
                    };
                    out_stmts.push(MirStmt::Assign(new_place, new_rv));
                    poll_blocks[cur_bb_id].stmts.extend(out_stmts);
                }
                MirStmt::Call {
                    dest,
                    callee,
                    args,
                } => {
                    let mut out_stmts = Vec::new();
                    let new_args: Vec<Operand> = args
                        .iter()
                        .map(|a| {
                            rewrite_operand(
                                a,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            )
                        })
                        .collect();
                    if let Some(dest_lid) = dest {
                        if local_is_unit[*dest_lid] {
                            out_stmts.push(MirStmt::Call {
                                dest: None,
                                callee: callee.clone(),
                                args: new_args,
                            });
                        } else {
                            let tmp = alloc_poll_temp(
                                &mut poll_locals,
                                orig.locals[*dest_lid].ty.clone(),
                            );
                            out_stmts.push(MirStmt::Call {
                                dest: Some(tmp),
                                callee: callee.clone(),
                                args: new_args,
                            });
                            out_stmts.push(MirStmt::Assign(
                                frame_field(&format!("__l{}", dest_lid)),
                                Rvalue::Use(Operand::Copy(Place::Local(tmp))),
                            ));
                        }
                    } else {
                        out_stmts.push(MirStmt::Call {
                            dest: None,
                            callee: callee.clone(),
                            args: new_args,
                        });
                    }
                    poll_blocks[cur_bb_id].stmts.extend(out_stmts);
                }
                MirStmt::CallIndirect {
                    dest,
                    callee,
                    args,
                } => {
                    let mut out_stmts = Vec::new();
                    let new_callee = rewrite_operand(
                        callee,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut out_stmts,
                    );
                    let new_args: Vec<Operand> = args
                        .iter()
                        .map(|a| {
                            rewrite_operand(
                                a,
                                &frame_name,
                                &orig.locals,
                                &local_is_unit,
                                &mut poll_locals,
                                &mut out_stmts,
                            )
                        })
                        .collect();
                    if let Some(dest_lid) = dest {
                        if local_is_unit[*dest_lid] {
                            out_stmts.push(MirStmt::CallIndirect {
                                dest: None,
                                callee: new_callee,
                                args: new_args,
                            });
                        } else {
                            let tmp = alloc_poll_temp(
                                &mut poll_locals,
                                orig.locals[*dest_lid].ty.clone(),
                            );
                            out_stmts.push(MirStmt::CallIndirect {
                                dest: Some(tmp),
                                callee: new_callee,
                                args: new_args,
                            });
                            out_stmts.push(MirStmt::Assign(
                                frame_field(&format!("__l{}", dest_lid)),
                                Rvalue::Use(Operand::Copy(Place::Local(tmp))),
                            ));
                        }
                    } else {
                        out_stmts.push(MirStmt::CallIndirect {
                            dest: None,
                            callee: new_callee,
                            args: new_args,
                        });
                    }
                    poll_blocks[cur_bb_id].stmts.extend(out_stmts);
                }
                MirStmt::Drop { place, ty, shallow } => {
                    let mut drop_stmts = Vec::new();
                    let new_place = rewrite_place(
                        place,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut drop_stmts,
                    );
                    poll_blocks[cur_bb_id].stmts.extend(drop_stmts);
                    poll_blocks[cur_bb_id].stmts.push(MirStmt::Drop {
                        place: new_place,
                        ty: ty.clone(),
                        shallow: *shallow,
                    });
                }
                MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask,
                    value,
                    arr_len,
                    vec_ty,
                } => {
                    let mut out_stmts = Vec::new();
                    let new_base_ptr = rewrite_operand(
                        base_ptr,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut out_stmts,
                    );
                    let new_offset = rewrite_operand(
                        offset,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut out_stmts,
                    );
                    let new_mask = mask.as_ref().map(|m| {
                        rewrite_operand(
                            m,
                            &frame_name,
                            &orig.locals,
                            &local_is_unit,
                            &mut poll_locals,
                            &mut out_stmts,
                        )
                    });
                    let new_value = rewrite_operand(
                        value,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut out_stmts,
                    );
                    out_stmts.push(MirStmt::SimdStore {
                        base_ptr: new_base_ptr,
                        offset: new_offset,
                        mask: new_mask,
                        value: new_value,
                        arr_len: *arr_len,
                        vec_ty: vec_ty.clone(),
                    });
                    poll_blocks[cur_bb_id].stmts.extend(out_stmts);
                }
                MirStmt::BoundsCheck { index, len } => {
                    let mut out_stmts = Vec::new();
                    let new_idx = rewrite_operand(
                        index,
                        &frame_name,
                        &orig.locals,
                        &local_is_unit,
                        &mut poll_locals,
                        &mut out_stmts,
                    );
                    out_stmts.push(MirStmt::BoundsCheck {
                        index: new_idx,
                        len: *len,
                    });
                    poll_blocks[cur_bb_id].stmts.extend(out_stmts);
                }
            }
        }

        // Rewrite block terminator
        let mut term_stmts = Vec::new();
        let new_term = match &orig_bb.terminator {
            Terminator::Goto(t) => Terminator::Goto(t + 1),
            Terminator::Branch {
                cond,
                then_bb,
                else_bb,
            } => {
                let new_cond = rewrite_operand(
                    cond,
                    &frame_name,
                    &orig.locals,
                    &local_is_unit,
                    &mut poll_locals,
                    &mut term_stmts,
                );
                Terminator::Branch {
                    cond: new_cond,
                    then_bb: then_bb + 1,
                    else_bb: else_bb + 1,
                }
            }
            Terminator::Return(opt_val) => {
                if has_result {
                    if let Some(val) = opt_val {
                        let new_val = rewrite_operand(
                            val,
                            &frame_name,
                            &orig.locals,
                            &local_is_unit,
                            &mut poll_locals,
                            &mut term_stmts,
                        );
                        term_stmts.push(MirStmt::Assign(
                            frame_field("__result"),
                            Rvalue::Use(new_val),
                        ));
                    }
                }
                term_stmts.push(MirStmt::Assign(
                    frame_field("__state"),
                    Rvalue::Use(Operand::ConstInt(-1, Type::I64)),
                ));
                Terminator::Return(Some(Operand::ConstInt(1, Type::I64)))
            }
            Terminator::Unreachable => Terminator::Unreachable,
            Terminator::Trap => Terminator::Trap,
        };
        poll_blocks[cur_bb_id].stmts.extend(term_stmts);
        poll_blocks[cur_bb_id].terminator = new_term;
    }

    // Build entry dispatch chain starting at block 0:
    // state == 0 -> bb 1; state == k -> resume_bb_k; else -> done_bb (return 1)
    let done_bb = poll_blocks.len();
    poll_blocks.push(BasicBlock {
        id: done_bb,
        stmts: Vec::new(),
        terminator: Terminator::Return(Some(Operand::ConstInt(1, Type::I64))),
        is_loop_header: false,
        loop_latch_target: None,
    });

    let mut all_cases: Vec<(i64, BlockId)> = Vec::with_capacity(1 + resume_targets.len());
    all_cases.push((0, 1));
    all_cases.extend(resume_targets);

    let mut dispatch_bb = 0usize;
    for (idx, &(st_val, target_bb)) in all_cases.iter().enumerate() {
        let is_last = idx + 1 == all_cases.len();
        let next_dispatch_bb = if is_last {
            done_bb
        } else {
            let id = poll_blocks.len();
            poll_blocks.push(BasicBlock {
                id,
                stmts: Vec::new(),
                terminator: Terminator::Unreachable,
                is_loop_header: false,
                loop_latch_target: None,
            });
            id
        };
        let cmp_tmp = alloc_poll_temp(&mut poll_locals, Type::Bool);
        poll_blocks[dispatch_bb].stmts.push(MirStmt::Assign(
            Place::Local(cmp_tmp),
            Rvalue::Binary(
                BinaryOp::Eq,
                Operand::Copy(frame_field("__state")),
                Operand::ConstInt(st_val, Type::I64),
            ),
        ));
        poll_blocks[dispatch_bb].terminator = Terminator::Branch {
            cond: Operand::Copy(Place::Local(cmp_tmp)),
            then_bb: target_bb,
            else_bb: next_dispatch_bb,
        };
        dispatch_bb = next_dispatch_bb;
    }

    let orig_fn_name = specialized_origins
        .get(&fn_name)
        .map(String::as_str)
        .unwrap_or(&fn_name);
    let frame_span = typed.functions[orig_fn_name].span;
    let frame_struct = StructInfo {
        name: frame_name,
        attrs: StructAttrs::default(),
        fields: frame_fields,
        field_spans: HashMap::new(),
        span: frame_span,
    };

    let poll_fn = MirFunction {
        name: format!("__poll_{}", fn_name),
        params: vec![0, 1],
        return_type: Type::I64,
        multiversion: None,
        fast_math: orig.fast_math,
        locals: poll_locals,
        blocks: poll_blocks,
    };

    (frame_struct, ctor_fn, poll_fn)
}
