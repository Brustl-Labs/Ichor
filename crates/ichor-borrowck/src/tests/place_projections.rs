use super::*;
use crate::check_single_fn_borrows;
use ichor_ast::*;
use ichor_span::Span;
use ichor_typeck::{StaticInfo, Type};

fn ref_ty(mutable: bool, inner: Type) -> Type {
    Type::Ref {
        mutable,
        inner: Box::new(inner),
    }
}

fn raw_ptr_ty(mutable: bool, inner: Type) -> Type {
    Type::RawPtr {
        mutable,
        inner: Box::new(inner),
    }
}

fn register_static(typed: &mut TypedProgram, name: &str, mutable: bool, ty: Type) {
    typed.statics.insert(
        name.to_string(),
        StaticInfo {
            name: name.to_string(),
            mutable,
            is_const: false,
            ty,
            init_value: None,
            span: Span::dummy(),
        },
    );
}

#[test]
fn nested_imm_ref_field_and_index_and_deref_assignments_reject_e0304() {
    let inner_ty = Type::Struct("Inner".into());
    let outer_ty = Type::Struct("Outer".into());
    let wrapper_ty = Type::Struct("Wrapper".into());
    let holder_ty = Type::Struct("Holder".into());
    let arr_ty = Type::Array {
        elem: Box::new(Type::I64),
        len: 4,
    };

    // Probe 4A: `r.inner.x = 99` where `r: &Outer` (and `mut r: &Outer`)
    for is_mut_binding in [false, true] {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "probe_4a", vec![("r", is_mut_binding, ref_ty(false, outer_ty.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), inner_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);

        let target = mk_expr(
            3,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(
                    2,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(1, ExprKind::Ident("r".into()), Span::new(0, 1))),
                        field: "inner".into(),
                    },
                    Span::new(0, 7),
                )),
                field: "x".into(),
            },
            Span::new(0, 9),
        );
        let value = mk_expr(4, ExprKind::IntLit(99), Span::new(12, 14));
        let f = mk_fn(
            "probe_4a",
            vec![mk_param_ast("r", is_mut_binding)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 15),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "probe 4A (mut={is_mut_binding}): expected E0304, got: {:?}",
            errs
        );
    }

    // Probe 4B: `s.r.inner.x = 99` where `s: &mut Wrapper` and `s.r: &Outer`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "probe_4b", vec![("s", false, ref_ty(true, wrapper_ty.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(true, wrapper_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), inner_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

        let target = mk_expr(
            4,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(
                    3,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(
                            2,
                            ExprKind::FieldAccess {
                                base: Box::new(mk_expr(1, ExprKind::Ident("s".into()), Span::new(0, 1))),
                                field: "r".into(),
                            },
                            Span::new(0, 3),
                        )),
                        field: "inner".into(),
                    },
                    Span::new(0, 9),
                )),
                field: "x".into(),
            },
            Span::new(0, 11),
        );
        let value = mk_expr(5, ExprKind::IntLit(99), Span::new(14, 16));
        let f = mk_fn(
            "probe_4b",
            vec![mk_param_ast("s", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 17),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "probe 4B: expected E0304, got: {:?}",
            errs
        );
    }

    // Probe 4C: `w.r.inner.x = 99` where `mut w: Wrapper` and `w.r: &Outer`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "probe_4c", vec![("w", true, wrapper_ty.clone())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), wrapper_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), inner_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

        let target = mk_expr(
            4,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(
                    3,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(
                            2,
                            ExprKind::FieldAccess {
                                base: Box::new(mk_expr(1, ExprKind::Ident("w".into()), Span::new(0, 1))),
                                field: "r".into(),
                            },
                            Span::new(0, 3),
                        )),
                        field: "inner".into(),
                    },
                    Span::new(0, 9),
                )),
                field: "x".into(),
            },
            Span::new(0, 11),
        );
        let value = mk_expr(5, ExprKind::IntLit(99), Span::new(14, 16));
        let f = mk_fn(
            "probe_4c",
            vec![mk_param_ast("w", true)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 17),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "probe 4C: expected E0304, got: {:?}",
            errs
        );
    }

    // Probe 4D: `r.arr[0] = 99` where `r: &Holder` and `r.arr: [i64; 4]`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "probe_4d", vec![("r", false, ref_ty(false, holder_ty.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(false, holder_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), arr_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

        let target = mk_expr(
            4,
            ExprKind::Index {
                base: Box::new(mk_expr(
                    2,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(1, ExprKind::Ident("r".into()), Span::new(0, 1))),
                        field: "arr".into(),
                    },
                    Span::new(0, 5),
                )),
                index: Box::new(mk_expr(3, ExprKind::IntLit(0), Span::new(6, 7))),
            },
            Span::new(0, 8),
        );
        let value = mk_expr(5, ExprKind::IntLit(99), Span::new(11, 13));
        let f = mk_fn(
            "probe_4d",
            vec![mk_param_ast("r", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 14),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "probe 4D: expected E0304, got: {:?}",
            errs
        );
    }

    // Probe 4E: `(*r).inner.x = 99` where `r: &Outer`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "probe_4e", vec![("r", false, ref_ty(false, outer_ty.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), outer_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), inner_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

        let target = mk_expr(
            4,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(
                    3,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(
                            2,
                            ExprKind::Deref(Box::new(mk_expr(
                                1,
                                ExprKind::Ident("r".into()),
                                Span::new(2, 3),
                            ))),
                            Span::new(1, 3),
                        )),
                        field: "inner".into(),
                    },
                    Span::new(0, 10),
                )),
                field: "x".into(),
            },
            Span::new(0, 12),
        );
        let value = mk_expr(5, ExprKind::IntLit(99), Span::new(15, 17));
        let f = mk_fn(
            "probe_4e",
            vec![mk_param_ast("r", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 18),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "probe 4E: expected E0304, got: {:?}",
            errs
        );
    }

    // Immutable raw pointer projection: `(*p).inner.x = 99` where `p: *const Outer`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "const_ptr_proj", vec![("p", false, raw_ptr_ty(false, outer_ty.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), raw_ptr_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), outer_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), inner_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

        let target = mk_expr(
            4,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(
                    3,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(
                            2,
                            ExprKind::Deref(Box::new(mk_expr(
                                1,
                                ExprKind::Ident("p".into()),
                                Span::new(2, 3),
                            ))),
                            Span::new(1, 3),
                        )),
                        field: "inner".into(),
                    },
                    Span::new(0, 10),
                )),
                field: "x".into(),
            },
            Span::new(0, 12),
        );
        let value = mk_expr(5, ExprKind::IntLit(99), Span::new(15, 17));
        let f = mk_fn(
            "const_ptr_proj",
            vec![mk_param_ast("p", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 18),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "const_ptr_proj: expected E0304, got: {:?}",
            errs
        );
    }
}

#[test]
fn nested_box_and_double_ref_deref_assignments_reject_e0304() {
    let box_i64 = Type::Box(Box::new(Type::I64));
    let holder_ty = Type::Struct("BoxHolder".into());

    // 1. `*r.b = 99` where `r: &BoxHolder` and `r.b: Box<i64>`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "deref_box_in_ref", vec![("r", false, ref_ty(false, holder_ty.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(false, holder_ty));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);

        let target = mk_expr(
            3,
            ExprKind::Deref(Box::new(mk_expr(
                2,
                ExprKind::FieldAccess {
                    base: Box::new(mk_expr(1, ExprKind::Ident("r".into()), Span::new(1, 2))),
                    field: "b".into(),
                },
                Span::new(1, 4),
            ))),
            Span::new(0, 4),
        );
        let value = mk_expr(4, ExprKind::IntLit(99), Span::new(7, 9));
        let f = mk_fn(
            "deref_box_in_ref",
            vec![mk_param_ast("r", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 10),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "expected E0304 for *r.b = 99, got: {:?}",
            errs
        );
    }

    // 2. `**rb = 99` where `rb: &Box<i64>`
    {
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "deref_ref_box", vec![("rb", false, ref_ty(false, box_i64.clone()))]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(false, box_i64.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), box_i64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);

        let target = mk_expr(
            3,
            ExprKind::Deref(Box::new(mk_expr(
                2,
                ExprKind::Deref(Box::new(mk_expr(1, ExprKind::Ident("rb".into()), Span::new(2, 4)))),
                Span::new(1, 4),
            ))),
            Span::new(0, 4),
        );
        let value = mk_expr(4, ExprKind::IntLit(99), Span::new(7, 9));
        let f = mk_fn(
            "deref_ref_box",
            vec![mk_param_ast("rb", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 10),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "expected E0304 for **rb = 99 (&Box<i64>), got: {:?}",
            errs
        );
    }

    // 3. `**rr = 99` where `rr: &&mut i64`
    {
        let mut typed = empty_typed();
        let rr_ty = ref_ty(false, ref_ty(true, Type::I64));
        register_fn_sig(&mut typed, "deref_imm_mut_ref", vec![("rr", false, rr_ty.clone())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), rr_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(true, Type::I64));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);

        let target = mk_expr(
            3,
            ExprKind::Deref(Box::new(mk_expr(
                2,
                ExprKind::Deref(Box::new(mk_expr(1, ExprKind::Ident("rr".into()), Span::new(2, 4)))),
                Span::new(1, 4),
            ))),
            Span::new(0, 4),
        );
        let value = mk_expr(4, ExprKind::IntLit(99), Span::new(7, 9));
        let f = mk_fn(
            "deref_imm_mut_ref",
            vec![mk_param_ast("rr", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 10),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "expected E0304 for **rr = 99 (&&mut i64), got: {:?}",
            errs
        );
    }

    // 4. `**mr = 99` where `mr: &mut &i64`
    {
        let mut typed = empty_typed();
        let mr_ty = ref_ty(true, ref_ty(false, Type::I64));
        register_fn_sig(&mut typed, "deref_mut_imm_ref", vec![("mr", false, mr_ty.clone())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), mr_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(false, Type::I64));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);

        let target = mk_expr(
            3,
            ExprKind::Deref(Box::new(mk_expr(
                2,
                ExprKind::Deref(Box::new(mk_expr(1, ExprKind::Ident("mr".into()), Span::new(2, 4)))),
                Span::new(1, 4),
            ))),
            Span::new(0, 4),
        );
        let value = mk_expr(4, ExprKind::IntLit(99), Span::new(7, 9));
        let f = mk_fn(
            "deref_mut_imm_ref",
            vec![mk_param_ast("mr", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 10),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "expected E0304 for **mr = 99 (&mut &i64), got: {:?}",
            errs
        );
    }
}

#[test]
fn valid_mutable_field_rebindings_and_deref_mutations_pass() {
    let outer_ty = Type::Struct("Outer".into());
    let wrapper_ty = Type::Struct("Wrapper".into());

    // 1. `w.r = p` where `mut w: Wrapper` (`w.r: &Outer`), `p: &Outer`
    {
        let mut typed = empty_typed();
        register_fn_sig(
            &mut typed,
            "rebind_owned_mut_field",
            vec![
                ("w", true, wrapper_ty.clone()),
                ("p", false, ref_ty(false, outer_ty.clone())),
            ],
        );
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), wrapper_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_ty(false, outer_ty.clone()));

        let target = mk_expr(
            2,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(1, ExprKind::Ident("w".into()), Span::new(0, 1))),
                field: "r".into(),
            },
            Span::new(0, 3),
        );
        let value = mk_expr(3, ExprKind::Ident("p".into()), Span::new(6, 7));
        let f = mk_fn(
            "rebind_owned_mut_field",
            vec![mk_param_ast("w", true), mk_param_ast("p", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 8),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid rebind w.r = p on mut struct to pass, got: {:?}",
            errs
        );
    }

    // 2. `w_ref.r = p` where `w_ref: &mut Wrapper` (`r: &Outer`), `p: &Outer`
    {
        let mut typed = empty_typed();
        register_fn_sig(
            &mut typed,
            "rebind_through_mut_ref",
            vec![
                ("w_ref", false, ref_ty(true, wrapper_ty.clone())),
                ("p", false, ref_ty(false, outer_ty.clone())),
            ],
        );
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ref_ty(true, wrapper_ty));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(false, outer_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_ty(false, outer_ty));

        let target = mk_expr(
            2,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(1, ExprKind::Ident("w_ref".into()), Span::new(0, 5))),
                field: "r".into(),
            },
            Span::new(0, 7),
        );
        let value = mk_expr(3, ExprKind::Ident("p".into()), Span::new(10, 11));
        let f = mk_fn(
            "rebind_through_mut_ref",
            vec![mk_param_ast("w_ref", false), mk_param_ast("p", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 12),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid rebind w_ref.r = p through &mut to pass, got: {:?}",
            errs
        );
    }

    // 3. `*out = p` where `out: &mut &i64`, `p: &i64`
    {
        let mut typed = empty_typed();
        let out_ty = ref_ty(true, view_i64());
        register_fn_sig(
            &mut typed,
            "rebind_out_param_ref",
            vec![("out", false, out_ty.clone()), ("p", false, view_i64())],
        );
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), out_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());

        let target = mk_expr(
            2,
            ExprKind::Deref(Box::new(mk_expr(1, ExprKind::Ident("out".into()), Span::new(1, 4)))),
            Span::new(0, 4),
        );
        let value = mk_expr(3, ExprKind::Ident("p".into()), Span::new(7, 8));
        let f = mk_fn(
            "rebind_out_param_ref",
            vec![mk_param_ast("out", false), mk_param_ast("p", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 9),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid *out = p on &mut &i64 to pass, got: {:?}",
            errs
        );
    }

    // 4. `*b = p` where `mut b: Box<&i64>`, `p: &i64`
    {
        let mut typed = empty_typed();
        let box_ref_ty = Type::Box(Box::new(view_i64()));
        register_fn_sig(
            &mut typed,
            "rebind_mut_box_ref",
            vec![("b", true, box_ref_ty.clone()), ("p", false, view_i64())],
        );
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), box_ref_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());

        let target = mk_expr(
            2,
            ExprKind::Deref(Box::new(mk_expr(1, ExprKind::Ident("b".into()), Span::new(1, 2)))),
            Span::new(0, 2),
        );
        let value = mk_expr(3, ExprKind::Ident("p".into()), Span::new(5, 6));
        let f = mk_fn(
            "rebind_mut_box_ref",
            vec![mk_param_ast("b", true), mk_param_ast("p", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 7),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid *b = p on mut Box<&i64> to pass, got: {:?}",
            errs
        );
    }

    // 5. `*ptr = 99` where `ptr: *mut i64` (non-mut binding)
    {
        let mut typed = empty_typed();
        let ptr_ty = raw_ptr_ty(true, Type::I64);
        register_fn_sig(&mut typed, "write_mut_raw_ptr", vec![("ptr", false, ptr_ty.clone())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), ptr_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);

        let target = mk_expr(
            2,
            ExprKind::Deref(Box::new(mk_expr(1, ExprKind::Ident("ptr".into()), Span::new(1, 4)))),
            Span::new(0, 4),
        );
        let value = mk_expr(3, ExprKind::IntLit(99), Span::new(7, 9));
        let f = mk_fn(
            "write_mut_raw_ptr",
            vec![mk_param_ast("ptr", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 10),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid *ptr = 99 on *mut i64 to pass, got: {:?}",
            errs
        );
    }
}

#[test]
fn static_mut_projected_and_aliased_escapes_reject_e0604() {
    let holder_ty = Type::Struct("Holder".into());

    // Probe 6A: `G.r = p` where `static mut G: Holder`, `p: &i64`
    {
        let mut typed = empty_typed();
        register_static(&mut typed, "G", true, holder_ty.clone());
        register_fn_sig(&mut typed, "probe_6a", vec![("p", false, view_i64())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());

        let target = mk_expr(
            2,
            ExprKind::FieldAccess {
                base: Box::new(mk_expr(1, ExprKind::Ident("G".into()), Span::new(0, 1))),
                field: "r".into(),
            },
            Span::new(0, 3),
        );
        let value = mk_expr(3, ExprKind::Ident("p".into()), Span::new(6, 7));
        let f = mk_fn(
            "probe_6a",
            vec![mk_param_ast("p", false)],
            vec![Stmt {
                kind: StmtKind::Assign { target, value },
                span: Span::new(0, 8),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0604"),
            "probe 6A (G.r = p): expected E0604, got: {:?}",
            errs
        );
    }

    // `&mut`-aliased static field write: `let g = &mut G; g.r = p;`
    {
        let mut typed = empty_typed();
        register_static(&mut typed, "G", true, holder_ty.clone());
        register_fn_sig(&mut typed, "aliased_static_field", vec![("p", false, view_i64())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), ref_ty(true, holder_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_ty(true, holder_ty.clone()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), view_i64());

        let let_g = Stmt {
            kind: StmtKind::Let {
                name: "g".into(),
                mutable: false,
                ty: None,
                init: mk_expr(
                    2,
                    ExprKind::Borrow {
                        mutable: true,
                        expr: Box::new(mk_expr(1, ExprKind::Ident("G".into()), Span::new(13, 14))),
                    },
                    Span::new(8, 14),
                ),
            },
            span: Span::new(0, 15),
        };
        let assign = Stmt {
            kind: StmtKind::Assign {
                target: mk_expr(
                    4,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(3, ExprKind::Ident("g".into()), Span::new(16, 17))),
                        field: "r".into(),
                    },
                    Span::new(16, 19),
                ),
                value: mk_expr(5, ExprKind::Ident("p".into()), Span::new(22, 23)),
            },
            span: Span::new(16, 24),
        };
        let f = mk_fn(
            "aliased_static_field",
            vec![mk_param_ast("p", false)],
            vec![let_g, assign],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0604"),
            "aliased static field (let g = &mut G; g.r = p): expected E0604, got: {:?}",
            errs
        );
    }

    // `&mut`-aliased static field deref write: `let r = &mut G.r; *r = p;`
    {
        let mut typed = empty_typed();
        register_static(&mut typed, "G", true, holder_ty.clone());
        register_fn_sig(&mut typed, "aliased_static_deref", vec![("p", false, view_i64())]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_ty(true, view_i64()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), ref_ty(true, view_i64()));
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), view_i64());

        let let_r = Stmt {
            kind: StmtKind::Let {
                name: "r".into(),
                mutable: false,
                ty: None,
                init: mk_expr(
                    3,
                    ExprKind::Borrow {
                        mutable: true,
                        expr: Box::new(mk_expr(
                            2,
                            ExprKind::FieldAccess {
                                base: Box::new(mk_expr(1, ExprKind::Ident("G".into()), Span::new(13, 14))),
                                field: "r".into(),
                            },
                            Span::new(13, 16),
                        )),
                    },
                    Span::new(8, 16),
                ),
            },
            span: Span::new(0, 17),
        };
        let assign = Stmt {
            kind: StmtKind::Assign {
                target: mk_expr(
                    5,
                    ExprKind::Deref(Box::new(mk_expr(4, ExprKind::Ident("r".into()), Span::new(19, 20)))),
                    Span::new(18, 20),
                ),
                value: mk_expr(6, ExprKind::Ident("p".into()), Span::new(23, 24)),
            },
            span: Span::new(18, 25),
        };
        let f = mk_fn(
            "aliased_static_deref",
            vec![mk_param_ast("p", false)],
            vec![let_r, assign],
            None,
        );
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0604"),
            "aliased static deref (let r = &mut G.r; *r = p): expected E0604, got: {:?}",
            errs
        );
    }

    // Valid non-reference static field write: `G.x = 42`
    {
        let mut typed = empty_typed();
        register_static(&mut typed, "G", true, holder_ty.clone());
        register_fn_sig(&mut typed, "valid_static_int_field", vec![]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);

        let assign = Stmt {
            kind: StmtKind::Assign {
                target: mk_expr(
                    2,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(1, ExprKind::Ident("G".into()), Span::new(0, 1))),
                        field: "x".into(),
                    },
                    Span::new(0, 3),
                ),
                value: mk_expr(3, ExprKind::IntLit(42), Span::new(6, 8)),
            },
            span: Span::new(0, 9),
        };
        let f = mk_fn("valid_static_int_field", vec![], vec![assign], None);
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid non-ref static field write G.x = 42 to pass, got: {:?}",
            errs
        );
    }

    // Valid `'static`-to-`static` field write: `G.r = &STATIC_VAL`
    {
        let mut typed = empty_typed();
        register_static(&mut typed, "G", true, holder_ty.clone());
        register_static(&mut typed, "STATIC_VAL", false, Type::I64);
        register_fn_sig(&mut typed, "valid_static_to_static_ref", vec![]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());

        let assign = Stmt {
            kind: StmtKind::Assign {
                target: mk_expr(
                    2,
                    ExprKind::FieldAccess {
                        base: Box::new(mk_expr(1, ExprKind::Ident("G".into()), Span::new(0, 1))),
                        field: "r".into(),
                    },
                    Span::new(0, 3),
                ),
                value: mk_expr(
                    4,
                    ExprKind::Borrow {
                        mutable: false,
                        expr: Box::new(mk_expr(3, ExprKind::Ident("STATIC_VAL".into()), Span::new(7, 17))),
                    },
                    Span::new(6, 17),
                ),
            },
            span: Span::new(0, 18),
        };
        let f = mk_fn("valid_static_to_static_ref", vec![], vec![assign], None);
        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.is_empty(),
            "expected valid static-to-static ref write G.r = &STATIC_VAL to pass, got: {:?}",
            errs
        );
    }
}
