use super::*;
use crate::check_single_fn_borrows;
use ichor_ast::*;
use ichor_span::Span;
use ichor_typeck::{EnumInfo, EnumVariantInfo, FnSig, StructInfo, Type};

#[test]
fn block_expr_and_unsafe_block_propagate_origins_e0309_and_e0310() {
    // Case 1: `let r = { &x }; return r;` -> E0309
    let mut typed = empty_typed();
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), view_i64());

    let fn_block = mk_fn(
        "bad_block",
        vec![],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "x".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(1, ExprKind::IntLit(42), Span::new(1, 3)),
                },
                span: Span::new(0, 10),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        4,
                        ExprKind::BlockExpr(Block {
                            stmts: vec![],
                            tail_expr: Some(Box::new(mk_expr(
                                3,
                                ExprKind::Borrow {
                                    mutable: false,
                                    expr: Box::new(mk_expr(
                                        2,
                                        ExprKind::Ident("x".into()),
                                        Span::new(15, 16),
                                    )),
                                },
                                Span::new(14, 16),
                            ))),
                            span: Span::new(12, 18),
                        }),
                        Span::new(12, 18),
                    ),
                },
                span: Span::new(11, 19),
            },
            Stmt {
                kind: StmtKind::Return(Some(mk_expr(
                    5,
                    ExprKind::Ident("r".into()),
                    Span::new(20, 21),
                ))),
                span: Span::new(20, 22),
            },
        ],
        None,
    );
    let errs = check_single_fn_borrows(&fn_block, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0309"),
        "expected E0309 for BlockExpr return, got: {:?}",
        errs
    );

    // Case 2: UnsafeBlock inner local escape -> E0310
    let fn_unsafe = mk_fn(
        "bad_unsafe_scope",
        vec![],
        vec![Stmt {
            kind: StmtKind::Let {
                name: "r".into(),
                mutable: false,
                ty: None,
                init: mk_expr(
                    4,
                    ExprKind::UnsafeBlock(Block {
                        stmts: vec![Stmt {
                            kind: StmtKind::Let {
                                name: "inner".into(),
                                mutable: false,
                                ty: None,
                                init: mk_expr(1, ExprKind::IntLit(1), Span::new(5, 6)),
                            },
                            span: Span::new(4, 10),
                        }],
                        tail_expr: Some(Box::new(mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("inner".into()),
                                    Span::new(15, 20),
                                )),
                            },
                            Span::new(14, 20),
                        ))),
                        span: Span::new(2, 22),
                    }),
                    Span::new(2, 22),
                ),
            },
            span: Span::new(0, 23),
        }],
        None,
    );
    let errs = check_single_fn_borrows(&fn_unsafe, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0310"),
        "expected E0310 for UnsafeBlock inner local escape, got: {:?}",
        errs
    );
}


#[test]
fn if_expr_merges_origins_and_promotes_borrows() {
    let mut typed = empty_typed();
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::Bool);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(9)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(10)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(11)), view_i64());

    // `let mut x = 1; let r = if true { &x } else { &x }; x = 2; return r;`
    // Should report BOTH E0307 (mutating borrowed x) AND E0309 (returning local ref).
    let f = mk_fn(
        "bad_if",
        vec![],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "x".into(),
                    mutable: true,
                    ty: None,
                    init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                },
                span: Span::new(0, 5),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        7,
                        ExprKind::IfExpr {
                            cond: Box::new(mk_expr(2, ExprKind::BoolLit(true), Span::new(10, 14))),
                            then_block: Block {
                                stmts: vec![],
                                tail_expr: Some(Box::new(mk_expr(
                                    4,
                                    ExprKind::Borrow {
                                        mutable: false,
                                        expr: Box::new(mk_expr(
                                            3,
                                            ExprKind::Ident("x".into()),
                                            Span::new(18, 19),
                                        )),
                                    },
                                    Span::new(17, 19),
                                ))),
                                span: Span::new(16, 20),
                            },
                            else_branch: Some(Box::new(mk_expr(
                                6,
                                ExprKind::Borrow {
                                    mutable: false,
                                    expr: Box::new(mk_expr(
                                        5,
                                        ExprKind::Ident("x".into()),
                                        Span::new(26, 27),
                                    )),
                                },
                                Span::new(25, 27),
                            ))),
                        },
                        Span::new(8, 28),
                    ),
                },
                span: Span::new(6, 29),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(9, ExprKind::Ident("x".into()), Span::new(30, 31)),
                    value: mk_expr(10, ExprKind::IntLit(2), Span::new(34, 35)),
                },
                span: Span::new(30, 36),
            },
            Stmt {
                kind: StmtKind::Return(Some(mk_expr(
                    11,
                    ExprKind::Ident("r".into()),
                    Span::new(40, 41),
                ))),
                span: Span::new(38, 42),
            },
        ],
        None,
    );

    let errs = check_single_fn_borrows(&f, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0307"),
        "expected E0307 for mutating x borrowed via IfExpr, got: {:?}",
        errs
    );
    assert!(
        errs.iter().any(|d| d.code == "E0309"),
        "expected E0309 for returning IfExpr local ref, got: {:?}",
        errs
    );
}


#[test]
fn enum_variant_and_match_propagate_origins_e0309() {
    let mut typed = empty_typed();
    typed.enums.insert(
        "MaybeRef".into(),
        EnumInfo {
            name: "MaybeRef".into(),
            generics: vec![],
            variants: vec![EnumVariantInfo {
                name: "Has".into(),
                tag: 0,
                fields: vec![("0".into(), view_i64())],
                tuple_fields: vec![view_i64()],
                struct_fields: vec![],
                is_struct: false,
                is_tuple: true,
            }],
            span: Span::dummy(),
        },
    );
    let enum_ty = Type::Enum("MaybeRef".into());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), enum_ty.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), enum_ty.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), view_i64());
    let pat_span = Span::new(25, 26);
    typed
        .pattern_binding_types
        .insert((pat_span, "r".into()), view_i64());

    // `let x = 1; let m = MaybeRef::Has(&x); return match m { MaybeRef::Has(r) => r };`
    let f = mk_fn(
        "bad_match_enum",
        vec![],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "x".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                },
                span: Span::new(0, 5),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "m".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        4,
                        ExprKind::EnumVariant {
                            enum_name: Some("MaybeRef".into()),
                            variant: "Has".into(),
                            fields: EnumVariantInit::Tuple(vec![mk_expr(
                                3,
                                ExprKind::Borrow {
                                    mutable: false,
                                    expr: Box::new(mk_expr(
                                        2,
                                        ExprKind::Ident("x".into()),
                                        Span::new(14, 15),
                                    )),
                                },
                                Span::new(13, 15),
                            )]),
                        },
                        Span::new(8, 16),
                    ),
                },
                span: Span::new(6, 17),
            },
            Stmt {
                kind: StmtKind::Return(Some(mk_expr(
                    7,
                    ExprKind::Match {
                        scrutinee: Box::new(mk_expr(
                            5,
                            ExprKind::Ident("m".into()),
                            Span::new(20, 21),
                        )),
                        arms: vec![MatchArm {
                            pat: Pattern {
                                kind: PatternKind::TupleVariant {
                                    path: vec!["MaybeRef".into(), "Has".into()],
                                    fields: vec![Pattern {
                                        kind: PatternKind::Binding {
                                            name: "r".into(),
                                            mutable: false,
                                        },
                                        span: pat_span,
                                    }],
                                },
                                span: Span::new(22, 27),
                            },
                            guard: None,
                            body: mk_expr(6, ExprKind::Ident("r".into()), Span::new(30, 31)),
                            span: Span::new(22, 31),
                        }],
                    },
                    Span::new(18, 32),
                ))),
                span: Span::new(18, 33),
            },
        ],
        None,
    );

    let errs = check_single_fn_borrows(&f, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0309"),
        "expected E0309 for EnumVariant + Match local ref return, got: {:?}",
        errs
    );
}


#[test]
fn method_call_records_and_promotes_receiver_borrow_e0307_and_e0309() {
    let mut typed = empty_typed();
    let holder_ty = Type::Struct("Holder".into());
    typed.structs.insert(
        "Holder".into(),
        StructInfo {
            name: "Holder".into(),
            attrs: StructAttrs::default(),
            fields: vec![("val".into(), Type::I64)],
            field_spans: HashMap::new(),
            span: Span::dummy(),
        },
    );
    typed.functions.insert(
        "Holder__get_ref".into(),
        FnSig {
            name: "Holder__get_ref".into(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: vec![(
                "self".into(),
                false,
                Type::Ref {
                    mutable: false,
                    inner: Box::new(holder_ty.clone()),
                },
            )],
            return_type: view_i64(),
            multiversion: None,
            fast_math: false,
            span: Span::dummy(),
        },
    );
    typed
        .method_resolutions
        .insert((ModuleId::ROOT, LocalExprId(3)), ("Holder__get_ref".into(), Some(false)));

    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), holder_ty.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), holder_ty);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), view_i64());

    // `let mut h = Holder { val: 1 }; let r = h.get_ref(); h.val = 999; return r;`
    let f = mk_fn(
        "bad_method_borrow",
        vec![],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "h".into(),
                    mutable: true,
                    ty: None,
                    init: mk_expr(
                        1,
                        ExprKind::StructLit {
                            name: "Holder".into(),
                            type_args: vec![],
                            fields: vec![("val".into(), mk_expr(10, ExprKind::IntLit(1), Span::new(5, 6)))],
                        },
                        Span::new(1, 8),
                    ),
                },
                span: Span::new(0, 9),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        3,
                        ExprKind::MethodCall {
                            receiver: Box::new(mk_expr(
                                2,
                                ExprKind::Ident("h".into()),
                                Span::new(12, 13),
                            )),
                            method: "get_ref".into(),
                            args: vec![],
                        },
                        Span::new(12, 22),
                    ),
                },
                span: Span::new(10, 23),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(
                        5,
                        ExprKind::FieldAccess {
                            base: Box::new(mk_expr(
                                4,
                                ExprKind::Ident("h".into()),
                                Span::new(24, 25),
                            )),
                            field: "val".into(),
                        },
                        Span::new(24, 29),
                    ),
                    value: mk_expr(6, ExprKind::IntLit(999), Span::new(32, 35)),
                },
                span: Span::new(24, 36),
            },
            Stmt {
                kind: StmtKind::Return(Some(mk_expr(
                    7,
                    ExprKind::Ident("r".into()),
                    Span::new(38, 39),
                ))),
                span: Span::new(37, 40),
            },
        ],
        None,
    );

    let errs = check_single_fn_borrows(&f, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0307"),
        "expected E0307 for mutating h while method ref is live, got: {:?}",
        errs
    );
    assert!(
        errs.iter().any(|d| d.code == "E0309"),
        "expected E0309 for returning method ref to local h, got: {:?}",
        errs
    );
}


#[test]
fn call_expr_fn_ptr_propagates_origins_and_borrows() {
    let mut typed = empty_typed();
    let fn_ptr_ty = Type::FnPtr {
        params: vec![view_i64()],
        ret: Box::new(view_i64()),
        effects: vec![],
        is_unsafe: false,
        is_extern: false,
    };
    typed.functions.insert(
        "bad_call_expr".into(),
        FnSig {
            name: "bad_call_expr".into(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: vec![("f".into(), false, fn_ptr_ty.clone())],
            return_type: view_i64(),
            multiversion: None,
            fast_math: false,
            span: Span::dummy(),
        },
    );
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), fn_ptr_ty);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), view_i64());

    // `let mut x = 1; let r = (f)(&x); x = 2; return r;`
    let f = mk_fn(
        "bad_call_expr",
        vec![Param {
            name: "f".into(),
            mutable: false,
            mode: ParamMode::default(),
            ty: TypeExpr {
                kind: TypeExprKind::Unit,
                span: Span::dummy(),
            },
            span: Span::dummy(),
        }],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "x".into(),
                    mutable: true,
                    ty: None,
                    init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                },
                span: Span::new(0, 5),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        5,
                        ExprKind::CallExpr {
                            callee: Box::new(mk_expr(
                                2,
                                ExprKind::Ident("f".into()),
                                Span::new(10, 11),
                            )),
                            args: vec![mk_expr(
                                4,
                                ExprKind::Borrow {
                                    mutable: false,
                                    expr: Box::new(mk_expr(
                                        3,
                                        ExprKind::Ident("x".into()),
                                        Span::new(13, 14),
                                    )),
                                },
                                Span::new(12, 14),
                            )],
                        },
                        Span::new(10, 15),
                    ),
                },
                span: Span::new(8, 16),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(6, ExprKind::Ident("x".into()), Span::new(18, 19)),
                    value: mk_expr(7, ExprKind::IntLit(2), Span::new(22, 23)),
                },
                span: Span::new(18, 24),
            },
            Stmt {
                kind: StmtKind::Return(Some(mk_expr(
                    8,
                    ExprKind::Ident("r".into()),
                    Span::new(26, 27),
                ))),
                span: Span::new(25, 28),
            },
        ],
        None,
    );

    let errs = check_single_fn_borrows(&f, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0307"),
        "expected E0307 for mutating x borrowed via CallExpr, got: {:?}",
        errs
    );
    assert!(
        errs.iter().any(|d| d.code == "E0309"),
        "expected E0309 for returning CallExpr local ref, got: {:?}",
        errs
    );
}


#[test]
fn let_pat_tuple_destructuring_propagates_origins_and_borrows() {
    let mut typed = empty_typed();
    let tuple_ty = Type::Tuple(vec![view_i64(), Type::I64]);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), tuple_ty);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), view_i64());

    let r_span = Span::new(10, 11);
    let n_span = Span::new(13, 14);
    typed.pattern_binding_types.insert((r_span, "r".into()), view_i64());
    typed.pattern_binding_types.insert((n_span, "n".into()), Type::I64);

    // `let mut x = 1; let (r, n) = (&x, 2); x = 9; return r;`
    let f = mk_fn(
        "bad_let_pat",
        vec![],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "x".into(),
                    mutable: true,
                    ty: None,
                    init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                },
                span: Span::new(0, 5),
            },
            Stmt {
                kind: StmtKind::LetPat {
                    pat: Pattern {
                        kind: PatternKind::Tuple(vec![
                            Pattern {
                                kind: PatternKind::Binding {
                                    name: "r".into(),
                                    mutable: false,
                                },
                                span: r_span,
                            },
                            Pattern {
                                kind: PatternKind::Binding {
                                    name: "n".into(),
                                    mutable: false,
                                },
                                span: n_span,
                            },
                        ]),
                        span: Span::new(9, 15),
                    },
                    ty: None,
                    init: mk_expr(
                        5,
                        ExprKind::Tuple(vec![
                            mk_expr(
                                3,
                                ExprKind::Borrow {
                                    mutable: false,
                                    expr: Box::new(mk_expr(
                                        2,
                                        ExprKind::Ident("x".into()),
                                        Span::new(20, 21),
                                    )),
                                },
                                Span::new(19, 21),
                            ),
                            mk_expr(4, ExprKind::IntLit(2), Span::new(23, 24)),
                        ]),
                        Span::new(18, 25),
                    ),
                },
                span: Span::new(6, 26),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(6, ExprKind::Ident("x".into()), Span::new(28, 29)),
                    value: mk_expr(7, ExprKind::IntLit(9), Span::new(32, 33)),
                },
                span: Span::new(28, 34),
            },
            Stmt {
                kind: StmtKind::Return(Some(mk_expr(
                    8,
                    ExprKind::Ident("r".into()),
                    Span::new(36, 37),
                ))),
                span: Span::new(35, 38),
            },
        ],
        None,
    );

    let errs = check_single_fn_borrows(&f, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0307"),
        "expected E0307 for mutating x borrowed via LetPat, got: {:?}",
        errs
    );
    assert!(
        errs.iter().any(|d| d.code == "E0309"),
        "expected E0309 for returning LetPat local ref, got: {:?}",
        errs
    );
}

#[test]
fn loop_expr_break_val_propagates_origins_e0310_and_isolates_nested_loops() {
    let ref_i64 = Type::Ref {
        mutable: false,
        inner: Box::new(Type::I64),
    };

    // 1. Probe 5A: `r = loop { let inner = 42; break &inner; }` -> E0310
    let mut typed = empty_typed();
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), ref_i64.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());
    typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), ref_i64.clone());

    let bad_fn = mk_fn(
        "bad_loop_escape",
        vec![],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "outer".into(),
                    mutable: true,
                    ty: None,
                    init: mk_expr(1, ExprKind::IntLit(1), Span::new(10, 11)),
                },
                span: Span::new(0, 12),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: true,
                    ty: None,
                    init: mk_expr(
                        3,
                        ExprKind::Borrow {
                            mutable: false,
                            expr: Box::new(mk_expr(
                                2,
                                ExprKind::Ident("outer".into()),
                                Span::new(21, 26),
                            )),
                        },
                        Span::new(20, 26),
                    ),
                },
                span: Span::new(15, 27),
            },
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(4, ExprKind::Ident("r".into()), Span::new(30, 31)),
                    value: mk_expr(
                        8,
                        ExprKind::LoopExpr(Block {
                            stmts: vec![
                                Stmt {
                                    kind: StmtKind::Let {
                                        name: "inner".into(),
                                        mutable: false,
                                        ty: None,
                                        init: mk_expr(
                                            5,
                                            ExprKind::IntLit(42),
                                            Span::new(45, 47),
                                        ),
                                    },
                                    span: Span::new(35, 48),
                                },
                                Stmt {
                                    kind: StmtKind::BreakVal(Some(mk_expr(
                                        7,
                                        ExprKind::Borrow {
                                            mutable: false,
                                            expr: Box::new(mk_expr(
                                                6,
                                                ExprKind::Ident("inner".into()),
                                                Span::new(56, 61),
                                            )),
                                        },
                                        Span::new(55, 61),
                                    ))),
                                    span: Span::new(50, 62),
                                },
                            ],
                            tail_expr: None,
                            span: Span::new(33, 65),
                        }),
                        Span::new(33, 65),
                    ),
                },
                span: Span::new(30, 66),
            },
        ],
        None,
    );
    let bad_errs = check_single_fn_borrows(&bad_fn, &typed);
    assert!(
        bad_errs.iter().any(|d| d.code == "E0310"),
        "expected E0310 for escaping &inner from LoopExpr, got: {:?}",
        bad_errs
    );

    // 2. Nested StmtKind::Loop inside LoopExpr does not leak &inner into outer LoopExpr
    let mut tnested = typed.clone();
    tnested.expr_types.insert((ModuleId::ROOT, LocalExprId(9)), Type::I64);
    tnested.expr_types.insert((ModuleId::ROOT, LocalExprId(10)), ref_i64.clone());
    let nested_ok_fn = mk_fn(
        "nested_loop_isolated",
        vec![],
        vec![
            bad_fn.body.stmts[0].clone(),
            bad_fn.body.stmts[1].clone(),
            Stmt {
                kind: StmtKind::Assign {
                    target: mk_expr(4, ExprKind::Ident("r".into()), Span::new(30, 31)),
                    value: mk_expr(
                        8,
                        ExprKind::LoopExpr(Block {
                            stmts: vec![
                                Stmt {
                                    kind: StmtKind::Let {
                                        name: "inner".into(),
                                        mutable: false,
                                        ty: None,
                                        init: mk_expr(
                                            5,
                                            ExprKind::IntLit(42),
                                            Span::new(45, 47),
                                        ),
                                    },
                                    span: Span::new(35, 48),
                                },
                                Stmt {
                                    kind: StmtKind::Loop {
                                        body: Block {
                                            stmts: vec![Stmt {
                                                kind: StmtKind::BreakVal(Some(mk_expr(
                                                    7,
                                                    ExprKind::Borrow {
                                                        mutable: false,
                                                        expr: Box::new(mk_expr(
                                                            6,
                                                            ExprKind::Ident("inner".into()),
                                                            Span::new(56, 61),
                                                        )),
                                                    },
                                                    Span::new(55, 61),
                                                ))),
                                                span: Span::new(50, 62),
                                            }],
                                            tail_expr: None,
                                            span: Span::new(49, 63),
                                        },
                                    },
                                    span: Span::new(49, 63),
                                },
                                Stmt {
                                    kind: StmtKind::BreakVal(Some(mk_expr(
                                        10,
                                        ExprKind::Borrow {
                                            mutable: false,
                                            expr: Box::new(mk_expr(
                                                9,
                                                ExprKind::Ident("outer".into()),
                                                Span::new(71, 76),
                                            )),
                                        },
                                        Span::new(70, 76),
                                    ))),
                                    span: Span::new(65, 77),
                                },
                            ],
                            tail_expr: None,
                            span: Span::new(33, 80),
                        }),
                        Span::new(33, 80),
                    ),
                },
                span: Span::new(30, 81),
            },
        ],
        None,
    );
    let nested_errs = check_single_fn_borrows(&nested_ok_fn, &tnested);
    assert!(
        nested_errs.is_empty(),
        "expected nested StmtKind::Loop break not to leak into outer LoopExpr, got: {:?}",
        nested_errs
    );
}

