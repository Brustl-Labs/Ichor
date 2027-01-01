use std::collections::HashMap;

use super::*;
use crate::{check_borrows, check_single_fn_borrows, check_single_fn_borrows_with_expr_types};
use ichor_ast::*;
use ichor_span::Span;
use ichor_typeck::{EnumInfo, EnumVariantInfo, FnSig, StructInfo, Type, TypedProgram};

#[test]
fn destructured_non_copy_match_binding_enforces_use_after_move() {
    let mut structs = HashMap::new();
    structs.insert(
        "Payload".to_string(),
        StructInfo {
            name: "Payload".to_string(),
            attrs: StructAttrs::default(),
            fields: vec![("v".to_string(), Type::I64)],
            field_spans: HashMap::new(),
            span: Span::dummy(),
        },
    );
    let mut enums = HashMap::new();
    enums.insert(
        "Wrap".to_string(),
        EnumInfo {
            name: "Wrap".to_string(),
            generics: Vec::new(),
            variants: vec![EnumVariantInfo {
                name: "Has".to_string(),
                tag: 0,
                fields: vec![("0".to_string(), Type::Struct("Payload".to_string()))],
                tuple_fields: vec![Type::Struct("Payload".to_string())],
                struct_fields: Vec::new(),
                is_struct: false,
                is_tuple: true,
            }],
            span: Span::dummy(),
        },
    );
    let mut functions = HashMap::new();
    functions.insert(
        "consume".to_string(),
        FnSig {
            name: "consume".to_string(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: vec![("p".to_string(), false, Type::Struct("Payload".to_string()))],
            return_type: Type::Unit,
            multiversion: None,
            fast_math: false,
            span: Span::dummy(),
        },
    );
    functions.insert(
        "bad".to_string(),
        FnSig {
            name: "bad".to_string(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: vec![("w".to_string(), false, Type::Enum("Wrap".to_string()))],
            return_type: Type::Unit,
            multiversion: None,
            fast_math: false,
            span: Span::dummy(),
        },
    );

    let pat_span = Span::new(10, 11);
    let mut expr_types = HashMap::new();
    expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::Enum("Wrap".to_string()));
    expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::Struct("Payload".to_string()));
    expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::Unit);
    expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::Struct("Payload".to_string()));
    expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::Unit);
    expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::Unit);
    expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::Unit);

    let mut pattern_binding_types = HashMap::new();
    pattern_binding_types.insert((pat_span, "p".to_string()), Type::Struct("Payload".to_string()));

    let typed = TypedProgram {
        structs,
        enums,
        functions,
        statics: HashMap::new(),
        trait_impls: HashMap::new(),
        effects: HashMap::new(),
        effect_impls: HashMap::new(),
        fn_needs: HashMap::new(),
        fn_fails: HashMap::new(),
        fails_result_enums: HashMap::new(),
        try_catch_err_types: HashMap::new(),
        expr_types,
        pattern_binding_types,
        method_resolutions: HashMap::new(),
        method_receiver_modes: HashMap::new(),
        warnings: Vec::new(),
        lowered_program: None,
    };

    let prog = Program {
        items: vec![Item::Function(FnDef {
            name: "bad".to_string(),
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            generics: Vec::new(),
            where_bounds: Vec::new(),
            params: vec![Param {
                name: "w".to_string(),
                mutable: false,
                mode: ParamMode::default(),
                ty: TypeExpr {
                    kind: TypeExprKind::Named("Wrap".to_string()),
                    span: Span::dummy(),
                },
                span: Span::dummy(),
            }],
            return_type: None,
            fails: Vec::new(),
            needs: Vec::new(),
            attrs: Vec::new(),
            body: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Expr(Expr {
                        module_id: ModuleId::ROOT,
                        id: LocalExprId(7),
                        kind: ExprKind::Match {
                            scrutinee: Box::new(Expr {
                                module_id: ModuleId::ROOT,
                                id: LocalExprId(1),
                                kind: ExprKind::Ident("w".to_string()),
                                span: Span::new(1, 2),
                            }),
                            arms: vec![MatchArm {
                                pat: Pattern {
                                    kind: PatternKind::TupleVariant {
                                        path: vec!["Wrap".into(), "Has".into()],
                                        fields: vec![Pattern {
                                            kind: PatternKind::Binding {
                                                name: "p".into(),
                                                mutable: false,
                                            },
                                            span: pat_span,
                                        }],
                                    },
                                    span: Span::new(5, 12),
                                },
                                guard: None,
                                body: Expr {
                                    module_id: ModuleId::ROOT,
                                    id: LocalExprId(6),
                                    kind: ExprKind::BlockExpr(Block {
                                        stmts: vec![
                                            Stmt {
                                                kind: StmtKind::Expr(Expr {
                                                    module_id: ModuleId::ROOT,
                                                    id: LocalExprId(3),
                                                    kind: ExprKind::Call {
                                                        callee: "consume".to_string(),
                                                        type_args: Vec::new(),
                                                        args: vec![Expr {
                                                            module_id: ModuleId::ROOT,
                                                            id: LocalExprId(2),
                                                            kind: ExprKind::Ident("p".to_string()),
                                                            span: Span::new(20, 21),
                                                        }],
                                                    },
                                                    span: Span::new(15, 22),
                                                }),
                                                span: Span::new(15, 22),
                                            },
                                            Stmt {
                                                kind: StmtKind::Expr(Expr {
                                                    module_id: ModuleId::ROOT,
                                                    id: LocalExprId(5),
                                                    kind: ExprKind::Call {
                                                        callee: "consume".to_string(),
                                                        type_args: Vec::new(),
                                                        args: vec![Expr {
                                                            module_id: ModuleId::ROOT,
                                                            id: LocalExprId(4),
                                                            kind: ExprKind::Ident("p".to_string()),
                                                            span: Span::new(30, 31),
                                                        }],
                                                    },
                                                    span: Span::new(25, 32),
                                                }),
                                                span: Span::new(25, 32),
                                            },
                                        ],
                                        tail_expr: None,
                                        span: Span::new(14, 33),
                                    }),
                                    span: Span::new(14, 33),
                                },
                                span: Span::new(5, 33),
                            }],
                        },
                        span: Span::new(0, 35),
                    }),
                    span: Span::new(0, 35),
                }],
                tail_expr: None,
                span: Span::new(0, 35),
            },
            span: Span::new(0, 35),
        })],
    };

    let errs = check_borrows(&prog, &typed).expect_err("expected E0301 use-after-move");
    assert!(
        errs.iter().any(|d| d.code == "E0301"),
        "expected E0301, got: {:?}",
        errs
    );
}

#[test]
fn match_scrutinee_move_rejected_and_ref_match_allowed() {
    let box_i64 = Type::Box(Box::new(Type::I64));
    let wrap_ty = Type::Enum("Wrap".into());
    let ref_wrap_ty = Type::Ref {
        mutable: false,
        inner: Box::new(wrap_ty.clone()),
    };

    let mut typed = empty_typed();
    register_fn_sig(
        &mut typed,
        "bad_match_scrutinee",
        vec![("w", false, wrap_ty.clone())],
    );
    typed.enums.insert(
        "Wrap".into(),
        EnumInfo {
            name: "Wrap".into(),
            generics: Vec::new(),
            variants: vec![
                EnumVariantInfo {
                    name: "Has".into(),
                    tag: 0,
                    fields: vec![("0".into(), box_i64.clone())],
                    is_tuple: true,
                    is_struct: false,
                    tuple_fields: vec![box_i64.clone()],
                    struct_fields: vec![],
                },
                EnumVariantInfo {
                    name: "Empty".into(),
                    tag: 1,
                    fields: vec![],
                    is_tuple: false,
                    is_struct: false,
                    tuple_fields: vec![],
                    struct_fields: vec![],
                },
            ],
            span: Span::dummy(),
        },
    );
    let p_span = Span::new(12, 13);
    typed
        .pattern_binding_types
        .insert((p_span, "p".into()), box_i64.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), wrap_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(5)), wrap_ty.clone());

    // Owned match moves `w`, so using `w` afterward must emit E0301 (probe 3D)
    let bad_fn = mk_fn(
        "bad_match_scrutinee",
        vec![mk_param_ast("w", false)],
        vec![
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    4,
                    ExprKind::Match {
                        scrutinee: Box::new(mk_expr(
                            1,
                            ExprKind::Ident("w".into()),
                            Span::new(6, 7),
                        )),
                        arms: vec![
                            MatchArm {
                                pat: Pattern {
                                    kind: PatternKind::TupleVariant {
                                        path: vec!["Wrap".into(), "Has".into()],
                                        fields: vec![Pattern {
                                            kind: PatternKind::Binding {
                                                name: "p".into(),
                                                mutable: false,
                                            },
                                            span: p_span,
                                        }],
                                    },
                                    span: Span::new(8, 15),
                                },
                                guard: None,
                                body: mk_expr(2, ExprKind::IntLit(1), Span::new(18, 19)),
                                span: Span::new(8, 19),
                            },
                            MatchArm {
                                pat: Pattern {
                                    kind: PatternKind::Path(vec!["Wrap".into(), "Empty".into()]),
                                    span: Span::new(20, 30),
                                },
                                guard: None,
                                body: mk_expr(3, ExprKind::IntLit(0), Span::new(34, 35)),
                                span: Span::new(20, 35),
                            },
                        ],
                    },
                    Span::new(0, 36),
                )),
                span: Span::new(0, 36),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "w2".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(5, ExprKind::Ident("w".into()), Span::new(40, 41)),
                },
                span: Span::new(37, 42),
            },
        ],
        None,
    );
    let bad_errs = check_single_fn_borrows(&bad_fn, &typed);
    assert!(
        bad_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 for using scrutinee `w` after destructuring non-Copy payload, got: {:?}",
        bad_errs
    );

    // Matching over `&Enum` and binding a non-Copy payload must emit E0313
    let mut ref_typed = typed.clone();
    register_fn_sig(
        &mut ref_typed,
        "bad_ref_match_move",
        vec![("r", false, ref_wrap_ty.clone())],
    );
    register_fn_sig(
        &mut ref_typed,
        "good_ref_match_wildcard",
        vec![("r", false, ref_wrap_ty.clone())],
    );
    ref_typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(10)), ref_wrap_ty.clone());
    let bad_ref_fn = mk_fn(
        "bad_ref_match_move",
        vec![mk_param_ast("r", false)],
        vec![Stmt {
            kind: StmtKind::Expr(mk_expr(
                4,
                ExprKind::Match {
                    scrutinee: Box::new(mk_expr(
                        10,
                        ExprKind::Ident("r".into()),
                        Span::new(6, 7),
                    )),
                    arms: vec![
                        MatchArm {
                            pat: Pattern {
                                kind: PatternKind::TupleVariant {
                                    path: vec!["Wrap".into(), "Has".into()],
                                    fields: vec![Pattern {
                                        kind: PatternKind::Binding {
                                            name: "p".into(),
                                            mutable: false,
                                        },
                                        span: p_span,
                                    }],
                                },
                                span: Span::new(8, 15),
                            },
                            guard: None,
                            body: mk_expr(2, ExprKind::IntLit(1), Span::new(18, 19)),
                            span: Span::new(8, 19),
                        },
                        MatchArm {
                            pat: Pattern {
                                kind: PatternKind::Path(vec!["Wrap".into(), "Empty".into()]),
                                span: Span::new(20, 30),
                            },
                            guard: None,
                            body: mk_expr(3, ExprKind::IntLit(0), Span::new(34, 35)),
                            span: Span::new(20, 35),
                        },
                    ],
                },
                Span::new(0, 36),
            )),
            span: Span::new(0, 36),
        }],
        None,
    );
    let bad_ref_errs = check_single_fn_borrows(&bad_ref_fn, &ref_typed);
    assert!(
        bad_ref_errs.iter().any(|d| d.code == "E0313"),
        "expected E0313 for moving non-Copy payload out of &Enum, got: {:?}",
        bad_ref_errs
    );

    // Matching over `&Enum` without moving a non-Copy payload (e.g. wildcard) must pass
    // and must NOT mark `r` as moved.
    let good_fn = mk_fn(
        "good_ref_match_wildcard",
        vec![mk_param_ast("r", false)],
        vec![
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    4,
                    ExprKind::Match {
                        scrutinee: Box::new(mk_expr(
                            10,
                            ExprKind::Ident("r".into()),
                            Span::new(6, 7),
                        )),
                        arms: vec![
                            MatchArm {
                                pat: Pattern {
                                    kind: PatternKind::TupleVariant {
                                        path: vec!["Wrap".into(), "Has".into()],
                                        fields: vec![Pattern {
                                            kind: PatternKind::Wildcard,
                                            span: p_span,
                                        }],
                                    },
                                    span: Span::new(8, 15),
                                },
                                guard: None,
                                body: mk_expr(2, ExprKind::IntLit(1), Span::new(18, 19)),
                                span: Span::new(8, 19),
                            },
                            MatchArm {
                                pat: Pattern {
                                    kind: PatternKind::Path(vec!["Wrap".into(), "Empty".into()]),
                                    span: Span::new(20, 30),
                                },
                                guard: None,
                                body: mk_expr(3, ExprKind::IntLit(0), Span::new(34, 35)),
                                span: Span::new(20, 35),
                            },
                        ],
                    },
                    Span::new(0, 36),
                )),
                span: Span::new(0, 36),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "r2".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(10, ExprKind::Ident("r".into()), Span::new(40, 41)),
                },
                span: Span::new(37, 42),
            },
        ],
        None,
    );
    let good_errs = check_single_fn_borrows(&good_fn, &ref_typed);
    assert!(
        good_errs.is_empty(),
        "expected valid wildcard match over &Enum to pass with 0 errors, got: {:?}",
        good_errs
    );
}


#[test]
fn tuple_index_double_move_and_disjoint_borrows_and_moves() {
    let box_i64 = Type::Box(Box::new(Type::I64));
    let pair_box_ty = Type::Tuple(vec![box_i64.clone(), box_i64.clone()]);
    let pair_i64_ty = Type::Tuple(vec![Type::I64, Type::I64]);
    let mut_view_i64 = Type::Ref {
        mutable: true,
        inner: Box::new(Type::I64),
    };

    // 1. Disjoint tuple moves (`t.0` then `t.1`) must pass; double move of `t.0` must emit E0301 (probe 3E)
    let mut typed = empty_typed();
    register_fn_sig(
        &mut typed,
        "good_disjoint_tuple_move",
        vec![("t", false, pair_box_ty.clone())],
    );
    register_fn_sig(
        &mut typed,
        "bad_tuple_double_move",
        vec![("t", false, pair_box_ty.clone())],
    );
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), pair_box_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), pair_box_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(4)), box_i64.clone());

    let disjoint_move_fn = mk_fn(
        "good_disjoint_tuple_move",
        vec![mk_param_ast("t", false)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "a".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        2,
                        ExprKind::TupleIndex {
                            base: Box::new(mk_expr(
                                1,
                                ExprKind::Ident("t".into()),
                                Span::new(10, 11),
                            )),
                            index: 0,
                        },
                        Span::new(10, 13),
                    ),
                },
                span: Span::new(0, 14),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "b".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        4,
                        ExprKind::TupleIndex {
                            base: Box::new(mk_expr(
                                3,
                                ExprKind::Ident("t".into()),
                                Span::new(20, 21),
                            )),
                            index: 1,
                        },
                        Span::new(20, 23),
                    ),
                },
                span: Span::new(15, 24),
            },
        ],
        None,
    );
    let dm_errs = check_single_fn_borrows(&disjoint_move_fn, &typed);
    assert!(
        dm_errs.is_empty(),
        "expected disjoint tuple moves (t.0 then t.1) to pass, got: {:?}",
        dm_errs
    );

    let double_move_fn = mk_fn(
        "bad_tuple_double_move",
        vec![mk_param_ast("t", false)],
        vec![
            Stmt {
                kind: StmtKind::Let {
                    name: "a".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        2,
                        ExprKind::TupleIndex {
                            base: Box::new(mk_expr(
                                1,
                                ExprKind::Ident("t".into()),
                                Span::new(10, 11),
                            )),
                            index: 0,
                        },
                        Span::new(10, 13),
                    ),
                },
                span: Span::new(0, 14),
            },
            Stmt {
                kind: StmtKind::Let {
                    name: "b".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        4,
                        ExprKind::TupleIndex {
                            base: Box::new(mk_expr(
                                3,
                                ExprKind::Ident("t".into()),
                                Span::new(20, 21),
                            )),
                            index: 0,
                        },
                        Span::new(20, 23),
                    ),
                },
                span: Span::new(15, 24),
            },
        ],
        None,
    );
    let dmv_errs = check_single_fn_borrows(&double_move_fn, &typed);
    assert!(
        dmv_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 for double move of t.0, got: {:?}",
        dmv_errs
    );

    // 2. Disjoint `&mut t.0` & `&mut t.1` must pass; simultaneous `&mut t.0` must emit E0305 (probe 2A)
    let mut btyped = empty_typed();
    register_fn_sig(
        &mut btyped,
        "good_disjoint_mut",
        vec![("t", true, pair_i64_ty.clone())],
    );
    register_fn_sig(
        &mut btyped,
        "bad_overlap_mut",
        vec![("t", true, pair_i64_ty.clone())],
    );
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), pair_i64_ty.clone());
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), mut_view_i64.clone());
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(4)), pair_i64_ty.clone());
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(6)), mut_view_i64.clone());
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(7)), mut_view_i64.clone());
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(8)), Type::I64);
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(9)), mut_view_i64.clone());
    btyped
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(10)), Type::I64);

    let mk_tuple_mut_borrows = |name: &str, idx2: usize| {
        mk_fn(
            name,
            vec![mk_param_ast("t", true)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "r1".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: true,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::TupleIndex {
                                        base: Box::new(mk_expr(
                                            1,
                                            ExprKind::Ident("t".into()),
                                            Span::new(10, 11),
                                        )),
                                        index: 0,
                                    },
                                    Span::new(10, 13),
                                )),
                            },
                            Span::new(5, 13),
                        ),
                    },
                    span: Span::new(0, 14),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "r2".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            6,
                            ExprKind::Borrow {
                                mutable: true,
                                expr: Box::new(mk_expr(
                                    5,
                                    ExprKind::TupleIndex {
                                        base: Box::new(mk_expr(
                                            4,
                                            ExprKind::Ident("t".into()),
                                            Span::new(25, 26),
                                        )),
                                        index: idx2,
                                    },
                                    Span::new(25, 28),
                                )),
                            },
                            Span::new(20, 28),
                        ),
                    },
                    span: Span::new(15, 29),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            8,
                            ExprKind::Deref(Box::new(mk_expr(
                                7,
                                ExprKind::Ident("r1".into()),
                                Span::new(31, 33),
                            ))),
                            Span::new(30, 33),
                        ),
                        value: mk_expr(8, ExprKind::IntLit(1), Span::new(36, 37)),
                    },
                    span: Span::new(30, 38),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            10,
                            ExprKind::Deref(Box::new(mk_expr(
                                9,
                                ExprKind::Ident("r2".into()),
                                Span::new(41, 43),
                            ))),
                            Span::new(40, 43),
                        ),
                        value: mk_expr(10, ExprKind::IntLit(2), Span::new(46, 47)),
                    },
                    span: Span::new(40, 48),
                },
            ],
            None,
        )
    };

    let disjoint_borrow_errs =
        check_single_fn_borrows(&mk_tuple_mut_borrows("good_disjoint_mut", 1), &btyped);
    assert!(
        disjoint_borrow_errs.is_empty(),
        "expected disjoint &mut t.0 and &mut t.1 to pass, got: {:?}",
        disjoint_borrow_errs
    );

    let overlap_borrow_errs =
        check_single_fn_borrows(&mk_tuple_mut_borrows("bad_overlap_mut", 0), &btyped);
    assert!(
        overlap_borrow_errs.iter().any(|d| d.code == "E0305"),
        "expected E0305 for simultaneous &mut t.0 borrows, got: {:?}",
        overlap_borrow_errs
    );
}


#[test]
fn file_level_items_never_disable_move_checking() {
    let box_i64 = Type::Box(Box::new(Type::I64));
    let struct_ty = Type::Struct("Holder".into());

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
    register_fn_sig(&mut typed, "take_box", vec![("b", false, box_i64.clone())]);
    register_fn_sig(
        &mut typed,
        "take_struct",
        vec![("h", false, struct_ty.clone())],
    );
    register_fn_sig(
        &mut typed,
        "caller_box",
        vec![("b", false, box_i64.clone())],
    );
    register_fn_sig(
        &mut typed,
        "caller_struct",
        vec![("h", false, struct_ty.clone())],
    );
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), box_i64.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(3)), struct_ty.clone());
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(4)), struct_ty.clone());

    let take_box_fn = mk_fn("take_box", vec![mk_param_ast("b", false)], vec![], None);
    let take_struct_fn = mk_fn("take_struct", vec![mk_param_ast("h", false)], vec![], None);
    let caller_box_fn = mk_fn(
        "caller_box",
        vec![mk_param_ast("b", false)],
        vec![
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    10,
                    ExprKind::Call {
                        callee: "take_box".into(),
                        args: vec![mk_expr(1, ExprKind::Ident("b".into()), Span::new(10, 11))],
                        type_args: vec![],
                    },
                    Span::new(1, 12),
                )),
                span: Span::new(1, 12),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    11,
                    ExprKind::Call {
                        callee: "take_box".into(),
                        args: vec![mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21))],
                        type_args: vec![],
                    },
                    Span::new(13, 22),
                )),
                span: Span::new(13, 22),
            },
        ],
        None,
    );
    let caller_struct_fn = mk_fn(
        "caller_struct",
        vec![mk_param_ast("h", false)],
        vec![
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    12,
                    ExprKind::Call {
                        callee: "take_struct".into(),
                        args: vec![mk_expr(3, ExprKind::Ident("h".into()), Span::new(30, 31))],
                        type_args: vec![],
                    },
                    Span::new(23, 32),
                )),
                span: Span::new(23, 32),
            },
            Stmt {
                kind: StmtKind::Expr(mk_expr(
                    13,
                    ExprKind::Call {
                        callee: "take_struct".into(),
                        args: vec![mk_expr(4, ExprKind::Ident("h".into()), Span::new(40, 41))],
                        type_args: vec![],
                    },
                    Span::new(33, 42),
                )),
                span: Span::new(33, 42),
            },
        ],
        None,
    );

    let extra_items: Vec<(&str, Item)> = vec![
        (
            "const",
            Item::Const(ConstDef {
                name: "K".into(),
                visibility: Visibility::Private,
                ty: TypeExpr {
                    kind: TypeExprKind::Named("i64".into()),
                    span: Span::new(0, 3),
                },
                init: mk_expr(99, ExprKind::IntLit(1), Span::new(4, 5)),
                span: Span::new(0, 6),
            }),
        ),
        (
            "impl",
            Item::Impl(ImplDef {
                is_unsafe: false,
                generics: vec![],
                trait_ref: None,
                target_type: TypeExpr {
                    kind: TypeExprKind::Named("Holder".into()),
                    span: Span::new(0, 6),
                },
                assoc_types: vec![],
                consts: vec![],
                methods: vec![],
                span: Span::new(0, 10),
            }),
        ),
        (
            "trait",
            Item::Trait(TraitDef {
                name: "T".into(),
                visibility: Visibility::Private,
                generics: vec![],
                supertraits: vec![],
                assoc_types: vec![],
                methods: vec![],
                span: Span::new(0, 10),
            }),
        ),
        (
            "effect",
            Item::Effect(EffectDef {
                name: "E".into(),
                visibility: Visibility::Private,
                generics: vec![],
                operations: vec![],
                span: Span::new(0, 10),
            }),
        ),
        (
            "type_alias",
            Item::TypeAlias(TypeAliasDef {
                name: "Alias".into(),
                visibility: Visibility::Private,
                generics: vec![],
                ty: TypeExpr {
                    kind: TypeExprKind::Named("i64".into()),
                    span: Span::new(0, 3),
                },
                span: Span::new(0, 10),
            }),
        ),
        (
            "mod",
            Item::Mod(ModDef {
                name: "sub".into(),
                visibility: Visibility::Private,
                items: Some(vec![]),
                span: Span::new(0, 10),
            }),
        ),
    ];

    let mut param_modes = HashMap::new();
    param_modes.insert("take_box".into(), vec![ParamMode::Borrow]);
    param_modes.insert("take_struct".into(), vec![ParamMode::Borrow]);

    for (label, extra) in extra_items {
        let prog = Program {
            items: vec![
                extra,
                Item::Function(take_box_fn.clone()),
                Item::Function(take_struct_fn.clone()),
                Item::Function(caller_box_fn.clone()),
                Item::Function(caller_struct_fn.clone()),
            ],
        };
        let errs = check_borrows(&prog, &typed)
            .expect_err(&format!("expected E0301 with `{label}` item present"));
        let e0301_count = errs.iter().filter(|d| d.code == "E0301").count();
        assert!(
            e0301_count >= 2,
            "expected E0301 for both Box and struct double-move with `{label}` item, got: {errs:?}"
        );
    }

    // Also verify single-function incremental entry point with ParamMode::Borrow
    let single_box_errs = check_single_fn_borrows_with_expr_types(
        &caller_box_fn,
        &typed,
        &typed.expr_types,
        Some(&param_modes),
    );
    assert!(
        single_box_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 in check_single_fn_borrows_with_expr_types for Box, got: {single_box_errs:?}"
    );
    let single_struct_errs = check_single_fn_borrows_with_expr_types(
        &caller_struct_fn,
        &typed,
        &typed.expr_types,
        Some(&param_modes),
    );
    assert!(
        single_struct_errs.iter().any(|d| d.code == "E0301"),
        "expected E0301 in check_single_fn_borrows_with_expr_types for struct, got: {single_struct_errs:?}"
    );
}


#[test]
fn match_mut_ref_enum_moving_non_copy_emits_e0313() {
    let box_i64 = Type::Box(Box::new(Type::I64));
    let wrap_ty = Type::Enum("Wrap".into());
    let mut_ref_wrap_ty = Type::Ref {
        mutable: true,
        inner: Box::new(wrap_ty.clone()),
    };

    let mut typed = empty_typed();
    typed.enums.insert(
        "Wrap".into(),
        ichor_typeck::EnumInfo {
            name: "Wrap".into(),
            generics: Vec::new(),
            variants: vec![
                ichor_typeck::EnumVariantInfo {
                    name: "Has".into(),
                    tag: 0,
                    fields: vec![("0".into(), box_i64.clone())],
                    is_tuple: true,
                    is_struct: false,
                    tuple_fields: vec![box_i64.clone()],
                    struct_fields: vec![],
                },
                ichor_typeck::EnumVariantInfo {
                    name: "Empty".into(),
                    tag: 1,
                    fields: vec![],
                    is_tuple: false,
                    is_struct: false,
                    tuple_fields: vec![],
                    struct_fields: vec![],
                },
            ],
            span: Span::new(0, 10),
        },
    );
    let b_span = Span::new(12, 13);
    typed
        .pattern_binding_types
        .insert((b_span, "b".into()), box_i64.clone());
    register_fn_sig(
        &mut typed,
        "bad_mut_ref_match",
        vec![("r", false, mut_ref_wrap_ty.clone())],
    );
    typed
        .expr_types
        .insert((ModuleId::ROOT, LocalExprId(1)), mut_ref_wrap_ty.clone());

    let bad_fn = mk_fn(
        "bad_mut_ref_match",
        vec![mk_param_ast("r", false)],
        vec![Stmt {
            kind: StmtKind::Expr(mk_expr(
                4,
                ExprKind::Match {
                    scrutinee: Box::new(mk_expr(1, ExprKind::Ident("r".into()), Span::new(6, 7))),
                    arms: vec![
                        MatchArm {
                            pat: Pattern {
                                kind: PatternKind::TupleVariant {
                                    path: vec!["Wrap".into(), "Has".into()],
                                    fields: vec![Pattern {
                                        kind: PatternKind::Binding {
                                            name: "b".into(),
                                            mutable: false,
                                        },
                                        span: b_span,
                                    }],
                                },
                                span: Span::new(8, 15),
                            },
                            guard: None,
                            body: mk_expr(2, ExprKind::IntLit(1), Span::new(18, 19)),
                            span: Span::new(8, 19),
                        },
                        MatchArm {
                            pat: Pattern {
                                kind: PatternKind::Path(vec!["Wrap".into(), "Empty".into()]),
                                span: Span::new(20, 30),
                            },
                            guard: None,
                            body: mk_expr(3, ExprKind::IntLit(0), Span::new(34, 35)),
                            span: Span::new(20, 35),
                        },
                    ],
                },
                Span::new(0, 36),
            )),
            span: Span::new(0, 36),
        }],
        None,
    );

    let errs = check_single_fn_borrows(&bad_fn, &typed);
    assert!(
        errs.iter().any(|d| d.code == "E0313"),
        "expected E0313 for moving non-Copy payload out of &mut Enum, got: {errs:?}"
    );
}

