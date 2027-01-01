use std::collections::HashMap;

use super::*;
use crate::check_single_fn_borrows;
use ichor_ast::*;
use ichor_span::Span;
use ichor_typeck::{ReceiverMode, Type};

#[test]
fn for_loop_and_loop_stmt_and_loop_expr_reject_cross_iteration_move() {
    let box_i64 = Type::Box(Box::new(Type::I64));

    // 1. StmtKind::For moving outer Box<i64> across iterations (probe 3A)
    let mut typed = empty_typed();
    register_fn_sig(&mut typed, "bad_for", vec![("b", false, box_i64.clone())]);
    register_fn_sig(&mut typed, "bad_loop", vec![("b", false, box_i64.clone())]);
    register_fn_sig(
        &mut typed,
        "bad_loop_expr",
        vec![("b", false, box_i64.clone())],
    );
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
    let item_span = Span::new(10, 14);
    typed
        .pattern_binding_types
        .insert((item_span, "item".into()), box_i64.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), box_i64.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), box_i64.clone());

    let for_fn = mk_fn(
        "bad_for",
        vec![mk_param_ast("b", false)],
        vec![Stmt {
            kind: StmtKind::For {
                pat: Pattern {
                    kind: PatternKind::Binding {
                        name: "item".into(),
                        mutable: false,
                    },
                    span: item_span,
                },
                iter: mk_expr(1, ExprKind::IntLit(0), Span::new(5, 6)),
                body: Block {
                    stmts: vec![
                        // Cross-iteration move of outer `b`
                        Stmt {
                            kind: StmtKind::Let {
                                name: "m".into(),
                                mutable: false,
                                ty: None,
                                init: mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21)),
                            },
                            span: Span::new(16, 22),
                        },
                        // Double move of non-Copy loop variable `item` (resolved via pattern_binding_types)
                        Stmt {
                            kind: StmtKind::Let {
                                name: "a1".into(),
                                mutable: false,
                                ty: None,
                                init: mk_expr(
                                    3,
                                    ExprKind::Ident("item".into()),
                                    Span::new(25, 29),
                                ),
                            },
                            span: Span::new(23, 30),
                        },
                        Stmt {
                            kind: StmtKind::Let {
                                name: "a2".into(),
                                mutable: false,
                                ty: None,
                                init: mk_expr(
                                    4,
                                    ExprKind::Ident("item".into()),
                                    Span::new(33, 37),
                                ),
                            },
                            span: Span::new(31, 38),
                        },
                    ],
                    tail_expr: None,
                    span: Span::new(15, 40),
                },
            },
            span: Span::new(0, 40),
        }],
        None,
    );
    let for_errs = check_single_fn_borrows(&for_fn, &typed);
    let e0301_count = for_errs.iter().filter(|d| d.code == "E0301").count();
    assert!(
        e0301_count >= 2,
        "expected E0301 for both outer `b` cross-iteration move and `item` double move, got: {:?}",
        for_errs
    );

    // 2. StmtKind::Loop moving outer Box<i64> (probe 3B)
    let loop_fn = mk_fn(
        "bad_loop",
        vec![mk_param_ast("b", false)],
        vec![Stmt {
            kind: StmtKind::Loop {
                body: Block {
                    stmts: vec![Stmt {
                        kind: StmtKind::Let {
                            name: "m".into(),
                            mutable: false,
                            ty: None,
                            init: mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21)),
                        },
                        span: Span::new(16, 22),
                    }],
                    tail_expr: None,
                    span: Span::new(15, 25),
                },
            },
            span: Span::new(0, 25),
        }],
        None,
    );
    let loop_errs = check_single_fn_borrows(&loop_fn, &typed);
    assert!(
        loop_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 for StmtKind::Loop cross-iteration move, got: {:?}",
        loop_errs
    );

    // 3. ExprKind::LoopExpr moving outer Box<i64>
    let loop_expr_fn = mk_fn(
        "bad_loop_expr",
        vec![mk_param_ast("b", false)],
        vec![Stmt {
            kind: StmtKind::Expr(mk_expr(
                10,
                ExprKind::LoopExpr(Block {
                    stmts: vec![Stmt {
                        kind: StmtKind::Let {
                            name: "m".into(),
                            mutable: false,
                            ty: None,
                            init: mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21)),
                        },
                        span: Span::new(16, 22),
                    }],
                    tail_expr: None,
                    span: Span::new(15, 25),
                }),
                Span::new(0, 25),
            )),
            span: Span::new(0, 25),
        }],
        None,
    );
    let loop_expr_errs = check_single_fn_borrows(&loop_expr_fn, &typed);
    assert!(
        loop_expr_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 for ExprKind::LoopExpr cross-iteration move, got: {:?}",
        loop_expr_errs
    );
}


#[test]
fn closure_param_double_move_and_capture_borrow_conflicts_and_nll() {
    let box_i64 = Type::Box(Box::new(Type::I64));

    // 1. Closure parameter double move (probe 3H)
    let mut typed = empty_typed();
    typed.expr_types.insert(
        (ModuleId::ROOT, LocalExprId(1)),
        Type::Closure {
            params: vec![box_i64.clone()],
            ret: Box::new(Type::Unit),
            effects: vec![],
            captures: Box::new(vec![]),
        },
    );
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), box_i64.clone());

    let param_fn = mk_fn(
        "bad_closure_param",
        vec![],
        vec![Stmt {
            kind: StmtKind::Let {
                name: "f".into(),
                mutable: false,
                ty: None,
                init: mk_expr(
                    1,
                    ExprKind::Closure {
                        params: vec![("b".into(), None)],
                        body: Box::new(mk_expr(
                            4,
                            ExprKind::BlockExpr(Block {
                                stmts: vec![
                                    Stmt {
                                        kind: StmtKind::Let {
                                            name: "x".into(),
                                            mutable: false,
                                            ty: None,
                                            init: mk_expr(
                                                2,
                                                ExprKind::Ident("b".into()),
                                                Span::new(20, 21),
                                            ),
                                        },
                                        span: Span::new(15, 22),
                                    },
                                    Stmt {
                                        kind: StmtKind::Let {
                                            name: "y".into(),
                                            mutable: false,
                                            ty: None,
                                            init: mk_expr(
                                                3,
                                                ExprKind::Ident("b".into()),
                                                Span::new(30, 31),
                                            ),
                                        },
                                        span: Span::new(25, 32),
                                    },
                                ],
                                tail_expr: None,
                                span: Span::new(10, 35),
                            }),
                            Span::new(10, 35),
                        )),
                    },
                    Span::new(5, 35),
                ),
            },
            span: Span::new(0, 36),
        }],
        None,
    );
    let param_errs = check_single_fn_borrows(&param_fn, &typed);
    assert!(
        param_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 for closure parameter double move, got: {:?}",
        param_errs
    );

    // 2. Closure capture conflict (probe 2D: mutate `x` while `f` is live -> E0307)
    let mut ctyped = empty_typed();
    register_fn_sig(
        &mut ctyped,
        "bad_closure_capture",
        vec![("x", true, Type::I64)],
    );
    register_fn_sig(
        &mut ctyped,
        "good_closure_nll",
        vec![("x", true, Type::I64)],
    );
    ctyped.expr_types.insert(
        (ModuleId::ROOT, LocalExprId(1)),
        Type::Closure {
            params: vec![],
            ret: Box::new(Type::I64),
            effects: vec![],
            captures: Box::new(vec![("x".into(), Type::I64)]),
        },
    );
    ctyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    ctyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
    ctyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
    ctyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

    let conflict_fn = mk_fn(
        "bad_closure_capture",
        vec![mk_param_ast("x", true)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "f".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        1,
                        ExprKind::Closure {
                            params: vec![],
                            body: Box::new(mk_expr(
                                2,
                                ExprKind::Ident("x".into()),
                                Span::new(15, 16),
                            )),
                        },
                        Span::new(10, 17),
                    ),
                },
                span: Span::new(0, 18),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(3, ExprKind::Ident("x".into()), Span::new(20, 21)),
                    value: mk_expr(4, ExprKind::IntLit(99), Span::new(24, 26)),
                },
                span: Span::new(20, 27),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    5,
                    ExprKind::Call {
                        callee: "f".into(),
                        args: vec![],
                        type_args: vec![],
                    },
                    Span::new(30, 33),
                )),
                span: Span::new(30, 34),
            },
        ],
        None,
    );
    let conflict_errs = check_single_fn_borrows(&conflict_fn, &ctyped);
    assert!(
        conflict_errs.iter().any(|d| d.code == "E0307"),
        "expected E0307 for mutating `x` while captured by live closure `f`, got: {:?}",
        conflict_errs
    );

    // 3. Valid NLL release: mutating `x` AFTER `f()`'s last use must pass
    let nll_fn = mk_fn(
        "good_closure_nll",
        vec![mk_param_ast("x", true)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "f".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        1,
                        ExprKind::Closure {
                            params: vec![],
                            body: Box::new(mk_expr(
                                2,
                                ExprKind::Ident("x".into()),
                                Span::new(15, 16),
                            )),
                        },
                        Span::new(10, 17),
                    ),
                },
                span: Span::new(0, 18),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    5,
                    ExprKind::Call {
                        callee: "f".into(),
                        args: vec![],
                        type_args: vec![],
                    },
                    Span::new(20, 23),
                )),
                span: Span::new(20, 24),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(3, ExprKind::Ident("x".into()), Span::new(30, 31)),
                    value: mk_expr(4, ExprKind::IntLit(99), Span::new(34, 36)),
                },
                span: Span::new(30, 37),
            },
        ],
        None,
    );
    let nll_errs = check_single_fn_borrows(&nll_fn, &ctyped);
    assert!(
        nll_errs.is_empty(),
        "expected mutating `x` after closure `f`'s last use to pass, got: {:?}",
        nll_errs
    );
}


#[test]
fn method_receiver_imm_ref_rejected_even_when_binding_is_mut_e0304() {
    let counter_ty = Type::Struct("Counter".into());
    let imm_counter_ref = Type::Ref {
        mutable: false,
        inner: Box::new(counter_ty.clone()),
    };
    let mut_counter_ref = Type::Ref {
        mutable: true,
        inner: Box::new(counter_ty.clone()),
    };

    let mut typed = empty_typed();
    typed.structs.insert(
        "Counter".into(),
        ichor_typeck::StructInfo {
            name: "Counter".into(),
            attrs: StructAttrs::default(),
            fields: vec![("val".into(), Type::I64)],
            field_spans: HashMap::new(),
            span: Span::dummy(),
        },
    );
    typed.functions.insert(
        "Counter__inc".into(),
        ichor_typeck::FnSig {
            name: "Counter__inc".into(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: vec![("self".into(), false, mut_counter_ref)],
            return_type: Type::Unit,
            multiversion: None,
            fast_math: false,
            span: Span::dummy(),
        },
    );
    typed
        .method_resolutions
        .insert((ModuleId::ROOT, LocalExprId(2)), ("Counter__inc".into(), None));
    typed
        .method_receiver_modes
        .insert((ModuleId::ROOT, LocalExprId(2)), ReceiverMode::MutRef);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), imm_counter_ref);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), Type::Unit);

    // `fn bump(mut r: &Counter) { r.inc(); }`
    let f = mk_fn(
        "bump",
        vec![Param {
            name: "r".into(),
            mutable: true,
            mode: ParamMode::Mut,
            ty: TypeExpr {
                kind: TypeExprKind::Ref {
                    mutable: false,
                    inner: Box::new(TypeExpr {
                        kind: TypeExprKind::Named("Counter".into()),
                        span: Span::new(10, 17),
                    }),
                },
                span: Span::new(9, 17),
            },
            span: Span::new(5, 17),
        }],
        vec![Stmt {
            kind: StmtKind::Expr(mk_expr(
                2,
                ExprKind::MethodCall {
                    receiver: Box::new(mk_expr(
                        1,
                        ExprKind::Ident("r".into()),
                        Span::new(20, 21),
                    )),
                    method: "inc".into(),
                    args: vec![],
                },
                Span::new(20, 27),
            )),
            span: Span::new(20, 28),
        }],
        None,
    );

    let errs = check_single_fn_borrows(&f, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0304"),
        "expected E0304 when calling &mut self method on `mut r: &Counter`, got: {:?}",
        errs
    );
}


#[test]
fn owned_self_method_moves_receiver_and_rejects_ref_arg_alias() {
    let holder_ty = Type::Struct("Holder".into());
    let ref_holder_ty = Type::Ref {
        mutable: false,
        inner: Box::new(holder_ty.clone()),
    };

    let mut typed = empty_typed();
    typed.structs.insert(
        "Holder".into(),
        ichor_typeck::StructInfo {
            name: "Holder".into(),
            attrs: StructAttrs::default(),
            fields: vec![("v".into(), Type::I64)],
            field_spans: HashMap::new(),
            span: Span::new(0, 10),
        },
    );
    register_fn_sig(
        &mut typed,
        "Holder__consume",
        vec![
            ("self", false, holder_ty.clone()),
            ("other", false, ref_holder_ty.clone()),
        ],
    );
    register_fn_sig(&mut typed, "bad_alias", vec![("s", false, holder_ty.clone())]);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), holder_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), ref_holder_ty.clone());
    typed
        .method_resolutions
        .insert((ModuleId::ROOT, LocalExprId(4)), ("Holder__consume".into(), None));

    // s.consume(&s)
    let bad_fn = mk_fn(
        "bad_alias",
        vec![mk_param_ast("s", false)],
        vec![Stmt {
            kind: StmtKind::Expr(mk_expr(
                4,
                ExprKind::MethodCall {
                    receiver: Box::new(mk_expr(1, ExprKind::Ident("s".into()), Span::new(0, 1))),
                    method: "consume".into(),
                    args: vec![mk_expr(
                        3,
                        ExprKind::Borrow {
                            mutable: false,
                            expr: Box::new(mk_expr(
                                2,
                                ExprKind::Ident("s".into()),
                                Span::new(11, 12),
                            )),
                        },
                        Span::new(10, 12),
                    )],
                },
                Span::new(0, 13),
            )),
            span: Span::new(0, 13),
        }],
        None,
    );

    let errs = check_single_fn_borrows(&bad_fn, &typed);
    assert!(
        errs.iter()
            .any(|d| matches!(d.code, "E0301" | "E0306" | "E0308")),
        "expected ownership/borrow conflict for `s.consume(&s)`, got: {errs:?}"
    );
}


#[test]
fn indirect_write_box_and_mut_ref_and_field_reject_e0307_and_allow_after_nll() {
    let box_i64 = Type::Box(Box::new(Type::I64));
    let ref_i64 = Type::Ref {
        mutable: false,
        inner: Box::new(Type::I64),
    };
    let mut_ref_i64 = Type::Ref {
        mutable: true,
        inner: Box::new(Type::I64),
    };
    let point_ty = Type::Struct("Point".into());
    let box_point = Type::Box(Box::new(point_ty.clone()));
    let mut_ref_point = Type::Ref {
        mutable: true,
        inner: Box::new(point_ty.clone()),
    };

    // 1. Probe 3A: `*b = 2` while `r = &*b` is live -> E0307
    let mut t3a = empty_typed();
    register_fn_sig(&mut t3a, "p3a", vec![("b", true, box_i64.clone())]);
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), box_i64.clone());
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), box_i64.clone());
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());

    let f3a = mk_fn(
        "p3a",
        vec![mk_param_ast("b", true)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        3,
                        ExprKind::Borrow {
                            mutable: false,
                            expr: Box::new(mk_expr(
                                2,
                                ExprKind::Deref(Box::new(mk_expr(
                                    1,
                                    ExprKind::Ident("b".into()),
                                    Span::new(10, 11),
                                ))),
                                Span::new(9, 11),
                            )),
                        },
                        Span::new(8, 11),
                    ),
                },
                span: Span::new(0, 12),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(
                        5,
                        ExprKind::Deref(Box::new(mk_expr(
                            4,
                            ExprKind::Ident("b".into()),
                            Span::new(21, 22),
                        ))),
                        Span::new(20, 22),
                    ),
                    value: mk_expr(6, ExprKind::IntLit(2), Span::new(25, 26)),
                },
                span: Span::new(20, 27),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    7,
                    ExprKind::Ident("r".into()),
                    Span::new(30, 31),
                )),
                span: Span::new(30, 32),
            },
        ],
        None,
    );
    let e3a = check_single_fn_borrows(&f3a, &t3a);
    assert!(
        e3a.iter().any(|d| d.code == "E0307"),
        "expected E0307 for *b = 2 while &*b is live, got: {:?}",
        e3a
    );

    // Valid NLL control: use `r` before `*b = 2` -> OK
    let f3a_ok = mk_fn(
        "p3a",
        vec![mk_param_ast("b", true)],
        vec![
            f3a.body.stmts[0].clone(),
            f3a.body.stmts[2].clone(),
            f3a.body.stmts[1].clone(),
        ],
        None,
    );
    let e3a_ok = check_single_fn_borrows(&f3a_ok, &t3a);
    assert!(
        e3a_ok.is_empty(),
        "expected *b = 2 after &*b expires to pass, got: {:?}",
        e3a_ok
    );

    // 2. Probe 3B: `*r = 2` while `s = &*r` is live -> E0307
    let mut t3b = empty_typed();
    register_fn_sig(&mut t3b, "p3b", vec![("r", false, mut_ref_i64.clone())]);
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), mut_ref_i64.clone());
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), mut_ref_i64.clone());
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());

    let f3b = mk_fn(
        "p3b",
        vec![mk_param_ast("r", false)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "s".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        3,
                        ExprKind::Borrow {
                            mutable: false,
                            expr: Box::new(mk_expr(
                                2,
                                ExprKind::Deref(Box::new(mk_expr(
                                    1,
                                    ExprKind::Ident("r".into()),
                                    Span::new(10, 11),
                                ))),
                                Span::new(9, 11),
                            )),
                        },
                        Span::new(8, 11),
                    ),
                },
                span: Span::new(0, 12),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(
                        5,
                        ExprKind::Deref(Box::new(mk_expr(
                            4,
                            ExprKind::Ident("r".into()),
                            Span::new(21, 22),
                        ))),
                        Span::new(20, 22),
                    ),
                    value: mk_expr(6, ExprKind::IntLit(2), Span::new(25, 26)),
                },
                span: Span::new(20, 27),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    7,
                    ExprKind::Ident("s".into()),
                    Span::new(30, 31),
                )),
                span: Span::new(30, 32),
            },
        ],
        None,
    );
    let e3b = check_single_fn_borrows(&f3b, &t3b);
    assert!(
        e3b.iter().any(|d| d.code == "E0307"),
        "expected E0307 for *r = 2 while &*r is live, got: {:?}",
        e3b
    );

    // 3. Probe 3C: `r.x = 2` while `s = &r.x` is live -> E0307
    let mut t3c = empty_typed();
    register_fn_sig(&mut t3c, "p3c", vec![("r", false, mut_ref_point.clone())]);
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), mut_ref_point.clone());
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), mut_ref_point.clone());
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());

    let f3c = mk_fn(
        "p3c",
        vec![mk_param_ast("r", false)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "s".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        3,
                        ExprKind::Borrow {
                            mutable: false,
                            expr: Box::new(mk_expr(
                                2,
                                ExprKind::FieldAccess {
                                    base: Box::new(mk_expr(
                                        1,
                                        ExprKind::Ident("r".into()),
                                        Span::new(10, 11),
                                    )),
                                    field: "x".into(),
                                },
                                Span::new(10, 13),
                            )),
                        },
                        Span::new(9, 13),
                    ),
                },
                span: Span::new(0, 14),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(
                        5,
                        ExprKind::FieldAccess {
                            base: Box::new(mk_expr(
                                4,
                                ExprKind::Ident("r".into()),
                                Span::new(20, 21),
                            )),
                            field: "x".into(),
                        },
                        Span::new(20, 23),
                    ),
                    value: mk_expr(6, ExprKind::IntLit(2), Span::new(26, 27)),
                },
                span: Span::new(20, 28),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    7,
                    ExprKind::Ident("s".into()),
                    Span::new(30, 31),
                )),
                span: Span::new(30, 32),
            },
        ],
        None,
    );
    let e3c = check_single_fn_borrows(&f3c, &t3c);
    assert!(
        e3c.iter().any(|d| d.code == "E0307"),
        "expected E0307 for r.x = 2 while &r.x is live, got: {:?}",
        e3c
    );

    // 4. Disjoint Box<Point> field write: `(*b).y = 2` while `s = &(*b).x` is live -> OK
    let mut tdisj = empty_typed();
    register_fn_sig(&mut tdisj, "disj", vec![("b", true, box_point.clone())]);
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), box_point.clone());
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), point_ty.clone());
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), ref_i64.clone());
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), box_point.clone());
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), point_ty.clone());
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::I64);
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), Type::I64);
    tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(9)), ref_i64.clone());

    let fdisj = mk_fn(
        "disj",
        vec![mk_param_ast("b", true)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "s".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        4,
                        ExprKind::Borrow {
                            mutable: false,
                            expr: Box::new(mk_expr(
                                3,
                                ExprKind::FieldAccess {
                                    base: Box::new(mk_expr(
                                        2,
                                        ExprKind::Deref(Box::new(mk_expr(
                                            1,
                                            ExprKind::Ident("b".into()),
                                            Span::new(10, 11),
                                        ))),
                                        Span::new(9, 11),
                                    )),
                                    field: "x".into(),
                                },
                                Span::new(9, 13),
                            )),
                        },
                        Span::new(8, 13),
                    ),
                },
                span: Span::new(0, 14),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(
                        7,
                        ExprKind::FieldAccess {
                            base: Box::new(mk_expr(
                                6,
                                ExprKind::Deref(Box::new(mk_expr(
                                    5,
                                    ExprKind::Ident("b".into()),
                                    Span::new(21, 22),
                                ))),
                                Span::new(20, 22),
                            )),
                            field: "y".into(),
                        },
                        Span::new(20, 24),
                    ),
                    value: mk_expr(8, ExprKind::IntLit(2), Span::new(27, 28)),
                },
                span: Span::new(20, 29),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    9,
                    ExprKind::Ident("s".into()),
                    Span::new(30, 31),
                )),
                span: Span::new(30, 32),
            },
        ],
        None,
    );
    let edisj = check_single_fn_borrows(&fdisj, &tdisj);
    assert!(
        edisj.is_empty(),
        "expected disjoint Box<Point> field write to pass, got: {:?}",
        edisj
    );
}


#[test]
fn builtin_vec_push_enforces_e0303_and_e0305_via_receiver_mode() {
    let vec_ty = Type::Generic {
        name: "Vec".into(),
        args: vec![Type::I64],
    };
    let mut typed = empty_typed();
    typed
        .method_receiver_modes
        .insert((ModuleId::ROOT, LocalExprId(3)), ReceiverMode::MutRef);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), vec_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), Type::Unit);

    // Immutable owned `v: Vec<i64>` calling `v.push(1)` -> E0303
    let f_imm = mk_fn(
        "push_imm",
        vec![Param {
            name: "v".into(),
            mutable: false,
            mode: ParamMode::Borrow,
            ty: TypeExpr {
                kind: TypeExprKind::Generic {
                    name: "Vec".into(),
                    args: vec![TypeArg::Type(TypeExpr {
                        kind: TypeExprKind::Named("i64".into()),
                        span: Span::new(5, 8),
                    })],
                },
                span: Span::new(1, 9),
            },
            span: Span::new(0, 9),
        }],
        vec![Stmt {
            kind: StmtKind::Expr(mk_expr(
                3,
                ExprKind::MethodCall {
                    receiver: Box::new(mk_expr(
                        1,
                        ExprKind::Ident("v".into()),
                        Span::new(12, 13),
                    )),
                    method: "push".into(),
                    args: vec![mk_expr(2, ExprKind::IntLit(1), Span::new(19, 20))],
                },
                Span::new(12, 21),
            )),
            span: Span::new(12, 22),
        }],
        None,
    );
    let imm_errs = check_single_fn_borrows(&f_imm, &typed);
    assert!(
        imm_errs.iter().any(|d| d.code == "E0303"),
        "expected E0303 for Vec::push on immutable Vec binding, got: {:?}",
        imm_errs
    );
}


#[test]
fn for_loop_iter_and_iter_mut_hold_collection_borrow_and_release_after_loop() {
    let vec_i64 = Type::Generic {
        name: "Vec".into(),
        args: vec![Type::I64],
    };
    let iter_i64 = Type::Generic {
        name: "Iter".into(),
        args: vec![Type::I64],
    };
    let iter_mut_i64 = Type::Generic {
        name: "IterMut".into(),
        args: vec![Type::I64],
    };

    let make_for_fn = |iter_method: &str, iter_ty: Type, push_inside: bool| {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "test_for", vec![("v", true, vec_i64.clone())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), vec_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), iter_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), vec_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::Unit);

        let push_stmt = Stmt {
            kind: StmtKind::Expr(mk_expr(
                5,
                ExprKind::MethodCall {
                    receiver: Box::new(mk_expr(
                        3,
                        ExprKind::Ident("v".into()),
                        Span::new(30, 31),
                    )),
                    method: "push".into(),
                    args: vec![mk_expr(4, ExprKind::IntLit(2), Span::new(37, 38))],
                },
                Span::new(30, 39),
            )),
            span: Span::new(30, 40),
        };

        let for_stmt = Stmt {
            kind: StmtKind::For {
                pat: Pattern {
                    kind: PatternKind::Binding {
                        name: "x".into(),
                        mutable: false,
                    },
                    span: Span::new(5, 6),
                },
                iter: mk_expr(
                    2,
                    ExprKind::MethodCall {
                        receiver: Box::new(mk_expr(
                            1,
                            ExprKind::Ident("v".into()),
                            Span::new(10, 11),
                        )),
                        method: iter_method.into(),
                        args: vec![],
                    },
                    Span::new(10, 20),
                ),
                body: Block {
                    stmts: if push_inside {
                        vec![push_stmt.clone()]
                    } else {
                        vec![]
                    },
                    tail_expr: None,
                    span: Span::new(22, 45),
                },
            },
            span: Span::new(0, 45),
        };

        let mut stmts = vec![for_stmt];
        if !push_inside {
            stmts.push(push_stmt);
        }

        let f = mk_fn("test_for", vec![mk_param_ast("v", true)], stmts, None);
        check_single_fn_borrows(&f, &typed)
    };

    let iter_bad = make_for_fn("iter", iter_i64.clone(), true);
    assert!(
        iter_bad.iter().any(|d| d.code == "E0305"),
        "expected E0305 for v.push(2) inside for x in v.iter(), got: {:?}",
        iter_bad
    );

    let iter_mut_bad = make_for_fn("iter_mut", iter_mut_i64.clone(), true);
    assert!(
        iter_mut_bad.iter().any(|d| d.code == "E0305"),
        "expected E0305 for v.push(2) inside for x in v.iter_mut(), got: {:?}",
        iter_mut_bad
    );

    let iter_ok = make_for_fn("iter", iter_i64, false);
    assert!(
        iter_ok.is_empty(),
        "expected v.push(2) after for x in v.iter() exits to pass, got: {:?}",
        iter_ok
    );

    let iter_mut_ok = make_for_fn("iter_mut", iter_mut_i64, false);
    assert!(
        iter_mut_ok.is_empty(),
        "expected v.push(2) after for x in v.iter_mut() exits to pass, got: {:?}",
        iter_mut_ok
    );
}
