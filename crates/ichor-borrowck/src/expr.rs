use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ichor_ast::{EnumVariantInit, Expr, ExprKind, PatternKind};
use ichor_span::Diagnostic;
use ichor_typeck::Type;

use crate::cfg::{
    block_diverges, expr_diverges, is_const_literal, merge_branch_states, root_place_name,
};
use crate::types::{
    format_place_path, is_arena_type, BorrowChecker, BorrowKind, LoopValueFrame, Origin,
    PlaceOrigin, VarInfo, VarState,
};

impl<'a> BorrowChecker<'a> {
    /// `in_place_ctx`: true when reading through a deref/field/index without moving the base.
    pub(crate) fn check_expr(&mut self, expr: &Expr, in_place_ctx: bool) -> BTreeSet<Origin> {
        self.check_expr_with_holder(expr, in_place_ctx, None)
    }

    /// Unified exhaustive, holder-aware expression evaluator that checks moves/borrows
    /// and deterministically returns the inferred `Origin` set for every expression form.
    pub(crate) fn check_expr_with_holder(
        &mut self,
        expr: &Expr,
        in_place_ctx: bool,
        holder: Option<&str>,
    ) -> BTreeSet<Origin> {
        if self.expr_types
            .get(&expr.key())
            .map(|t| t.is_error())
            .unwrap_or(false)
        {
            return BTreeSet::new();
        }
        match &expr.kind {
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::CharLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::PathExpr(_)
            | ExprKind::UnitLit
            | ExprKind::Error => BTreeSet::new(),
            ExprKind::StringInterp { exprs, .. } => {
                for e in exprs {
                    self.check_expr(e, false);
                }
                BTreeSet::new()
            }
            ExprKind::Ident(name) => {
                let src_info = self
                    .find_var(name)
                    .map(|(_, info)| (info.origins.clone(), info.ty.clone()));
                let mut err = None;
                if let Some(info) = self.find_var_mut(name) {
                    match info.state {
                        VarState::Moved(mspan) => {
                            err = Some(
                                Diagnostic::error(
                                    "E0301",
                                    format!("use of moved value `{}`", name),
                                    expr.span,
                                )
                                .with_primary_label("value used here after move")
                                .with_secondary_span(mspan, "value moved here")
                                .with_note("value moved here", Some(mspan)),
                            );
                        }
                        VarState::MaybeMoved(mspan) => {
                            err = Some(
                                Diagnostic::error(
                                    "E0301",
                                    format!("use of possibly moved value `{}`", name),
                                    expr.span,
                                )
                                .with_primary_label("value used here after possible move")
                                .with_secondary_span(mspan, "value may have been moved here")
                                .with_note("value may have been moved here", Some(mspan)),
                            );
                        }
                        VarState::Initialized => {
                            if !in_place_ctx {
                                if let Some((mp, mstate)) = info.moved_paths.iter().next() {
                                    let (mspan, maybe) = match mstate {
                                        VarState::Moved(s) => (*s, false),
                                        VarState::MaybeMoved(s) => (*s, true),
                                        VarState::Initialized => unreachable!(),
                                    };
                                    let moved_str = format_place_path(name, mp);
                                    let headline = if maybe {
                                        format!("use of possibly partially moved value `{}`", name)
                                    } else {
                                        format!("use of partially moved value `{}`", name)
                                    };
                                    let note_text = if maybe {
                                        format!("`{}` may have been moved here", moved_str)
                                    } else {
                                        format!("`{}` moved here", moved_str)
                                    };
                                    err = Some(
                                        Diagnostic::error("E0301", headline, expr.span)
                                            .with_primary_label("value used here after partial move")
                                            .with_secondary_span(mspan, note_text.clone())
                                            .with_note(note_text, Some(mspan)),
                                    );
                                } else if !info.ty.is_copy() {
                                    if let Some(b) = info.borrows.first() {
                                        err = Some(
                                            Diagnostic::error(
                                                "E0308",
                                                format!(
                                                    "cannot move out of `{}` because it is borrowed",
                                                    name
                                                ),
                                                expr.span,
                                            )
                                            .with_note("borrow occurs here", Some(b.span)),
                                        );
                                    } else {
                                        info.state = VarState::Moved(expr.span);
                                        info.moved_paths.clear();
                                    }
                                } else {
                                    // Copy read: check if mutably borrowed
                                    if let Some(b) =
                                        info.borrows.iter().find(|b| b.kind == BorrowKind::Mut)
                                    {
                                        err = Some(
                                            Diagnostic::error(
                                                "E0306",
                                                format!(
                                                    "cannot use `{}` because it was mutably borrowed",
                                                    name
                                                ),
                                                expr.span,
                                            )
                                            .with_note("mutable borrow occurs here", Some(b.span)),
                                        );
                                    }
                                }
                            } else {
                                // Reading while mutably borrowed by someone else is forbidden
                                if let Some(b) =
                                    info.borrows.iter().find(|b| b.kind == BorrowKind::Mut)
                                {
                                    err = Some(
                                        Diagnostic::error(
                                            "E0306",
                                            format!(
                                                "cannot use `{}` because it was mutably borrowed",
                                                name
                                            ),
                                            expr.span,
                                        )
                                        .with_note("mutable borrow occurs here", Some(b.span)),
                                    );
                                }
                            }
                        }
                    }
                }
                if let Some(e) = err {
                    self.errors.push(e);
                }

                if let Some((origins, ty)) = src_info {
                    if !in_place_ctx {
                        if let Some(holder_name) = holder {
                            match ty {
                                Type::Ref { mutable: true, .. } => {
                                    // Exclusive `mut view T` was moved from `name` into `holder_name`:
                                    // transfer active borrow ownership so NLL on `name` does not
                                    // prematurely release the exclusive borrow while `holder_name` is live.
                                    self.transfer_borrows_holder(name, holder_name);
                                }
                                Type::Ref { mutable: false, .. } => {
                                    // Shared `view T` was copied: register shared borrows held by
                                    // `holder_name` on each underlying origin so they remain protected
                                    // even after `name` expires.
                                    self.register_shared_borrows_for_origins(
                                        &origins,
                                        holder_name,
                                        expr.span,
                                    );
                                }
                                other if self.type_contains_ref(&other) || !origins.is_empty() => {
                                    if !other.is_copy() {
                                        self.transfer_borrows_holder(name, holder_name);
                                    } else {
                                        self.register_shared_borrows_for_origins(
                                            &origins,
                                            holder_name,
                                            expr.span,
                                        );
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.check_expr(inner, false);
                BTreeSet::new()
            }
            ExprKind::Cast { expr: inner, .. } => self.check_expr_with_holder(inner, false, holder),
            ExprKind::Await(inner) => {
                let origins = self.check_expr_with_holder(inner, false, holder);
                self.check_await_suspension_safety(expr.span);
                origins
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.check_expr(lhs, false);
                self.check_expr(rhs, false);
                BTreeSet::new()
            }
            ExprKind::Borrow {
                mutable,
                expr: inner,
            } => {
                if let Some(name) = root_place_name(inner) {
                    let origins = self.origins_for_place_borrow(&name);
                    let borrow_holder = holder
                        .map(|s| s.to_string())
                        .or_else(|| Some(format!("__tmp_borrow_{}", expr.id)));
                    let path = self.owned_place_path(inner);
                    self.record_borrow(
                        &name,
                        &path,
                        Some(inner),
                        if *mutable {
                            BorrowKind::Mut
                        } else {
                            BorrowKind::Shared
                        },
                        borrow_holder,
                        expr.span,
                    );
                    origins
                } else {
                    self.check_expr(inner, false);
                    if !*mutable && is_const_literal(inner) {
                        BTreeSet::new()
                    } else {
                        self.temporary_origin(expr.span)
                    }
                }
            }
            ExprKind::Deref(inner) => {
                let res_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let inner_origins = if !in_place_ctx {
                    let is_move = !res_ty.is_copy();
                    match self.classify_place(expr) {
                        PlaceOrigin::ThroughRef => {
                            if is_move {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0313",
                                        format!(
                                            "cannot move non-Copy value of type `{}` out of borrowed view",
                                            res_ty
                                        ),
                                        expr.span,
                                    )
                                    .with_note(
                                        "borrow the value as `view T` instead of moving out of a dereferenced view",
                                        None,
                                    ),
                                );
                            }
                            self.check_expr(inner, true)
                        }
                        PlaceOrigin::ThroughIndex { through_ref } => {
                            if is_move {
                                let msg = if through_ref {
                                    format!(
                                        "cannot move non-Copy value of type `{}` out of borrowed array view",
                                        res_ty
                                    )
                                } else {
                                    format!(
                                        "cannot move non-Copy value of type `{}` out of indexed array",
                                        res_ty
                                    )
                                };
                                self.errors.push(
                                    Diagnostic::error("E0313", msg, expr.span).with_note(
                                        "borrow the element with `&...` instead of moving out of an indexed array",
                                        None,
                                    ),
                                );
                            }
                            self.check_expr(inner, true)
                        }
                        PlaceOrigin::Owned { root, path } => {
                            let use_span = if !is_move && matches!(inner.kind, ExprKind::Ident(_)) {
                                inner.span
                            } else {
                                expr.span
                            };
                            let o = self
                                .find_var(&root)
                                .map(|(_, info)| info.origins.clone())
                                .unwrap_or_default();
                            self.check_owned_place_access(&root, &path, is_move, use_span);
                            o
                        }
                        PlaceOrigin::Other => self.check_expr(inner, true),
                    }
                } else {
                    self.check_expr(inner, true)
                };

                if self.type_contains_ref(&res_ty) {
                    if !in_place_ctx {
                        if let Some(holder_name) = holder {
                            if !res_ty.is_copy() {
                                if let Some(root) = root_place_name(expr) {
                                    self.transfer_borrows_holder(&root, holder_name);
                                }
                            } else {
                                self.register_shared_borrows_for_origins(
                                    &inner_origins,
                                    holder_name,
                                    expr.span,
                                );
                            }
                        }
                    }
                    inner_origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::Call { callee, args, .. } => {
                self.check_call_with_holder(callee, args, holder)
            }
            ExprKind::CallExpr { callee, args } => {
                self.check_call_expr_with_holder(expr, callee, args, holder)
            }
            ExprKind::EnumVariant { fields, .. } => {
                let mut all_origins = BTreeSet::new();
                match fields {
                    EnumVariantInit::Unit => {}
                    EnumVariantInit::Tuple(es) => {
                        for e in es {
                            all_origins.extend(self.check_expr_with_holder(e, false, holder));
                        }
                    }
                    EnumVariantInit::Struct(fs) => {
                        for (_, v) in fs {
                            all_origins.extend(self.check_expr_with_holder(v, false, holder));
                        }
                    }
                }
                all_origins
            }
            ExprKind::SimdAssociatedCall { args, .. } => {
                let mut temp_holders = Vec::new();
                for arg in args {
                    if let ExprKind::Borrow {
                        mutable,
                        expr: inner,
                    } = &arg.kind
                    {
                        if let Some(name) = root_place_name(inner) {
                            let h = format!("__call_borrow_{}", arg.id);
                            let path = self.owned_place_path(inner);
                            self.record_borrow(
                                &name,
                                &path,
                                Some(inner),
                                if *mutable {
                                    BorrowKind::Mut
                                } else {
                                    BorrowKind::Shared
                                },
                                Some(h.clone()),
                                arg.span,
                            );
                            temp_holders.push(h);
                        }
                    } else {
                        self.check_expr(arg, false);
                    }
                }
                for h in temp_holders {
                    self.release_borrows_held_by(&h);
                }
                BTreeSet::new()
            }
            ExprKind::StructLit { fields, .. } => {
                let mut all_origins = BTreeSet::new();
                for (_, e) in fields {
                    all_origins.extend(self.check_expr_with_holder(e, false, holder));
                }
                all_origins
            }
            ExprKind::FieldAccess { base, field } => {
                let field_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let base_origins = if !in_place_ctx {
                    let is_move = !field_ty.is_copy();
                    match self.classify_place(expr) {
                        PlaceOrigin::ThroughRef => {
                            if is_move {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0313",
                                        format!(
                                            "cannot move non-Copy field `.{}` of type `{}` out of borrowed view",
                                            field, field_ty
                                        ),
                                        expr.span,
                                    )
                                    .with_note(
                                        "borrow the field with `&...` instead of moving it out of a `view`",
                                        None,
                                    ),
                                );
                            }
                            self.check_expr(base, true)
                        }
                        PlaceOrigin::ThroughIndex { through_ref } => {
                            if is_move {
                                let msg = if through_ref {
                                    format!(
                                        "cannot move non-Copy field `.{}` of type `{}` out of borrowed array view",
                                        field, field_ty
                                    )
                                } else {
                                    format!(
                                        "cannot move non-Copy field `.{}` of type `{}` out of indexed array",
                                        field, field_ty
                                    )
                                };
                                self.errors.push(
                                    Diagnostic::error("E0313", msg, expr.span).with_note(
                                        "borrow the field with `&...` instead of moving out of an indexed array",
                                        None,
                                    ),
                                );
                            }
                            self.check_expr(base, true)
                        }
                        PlaceOrigin::Owned { root, path } => {
                            let o = self
                                .find_var(&root)
                                .map(|(_, info)| info.origins.clone())
                                .unwrap_or_default();
                            self.check_owned_place_access(&root, &path, is_move, expr.span);
                            o
                        }
                        PlaceOrigin::Other => self.check_expr(base, true),
                    }
                } else {
                    self.check_expr(base, true)
                };

                if self.type_contains_ref(&field_ty) {
                    if !in_place_ctx {
                        if let Some(holder_name) = holder {
                            if !field_ty.is_copy() {
                                if let Some(root) = root_place_name(expr) {
                                    self.transfer_borrows_holder(&root, holder_name);
                                }
                            } else {
                                self.register_shared_borrows_for_origins(
                                    &base_origins,
                                    holder_name,
                                    expr.span,
                                );
                            }
                        }
                    }
                    base_origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::ArrayLit(elems) => {
                let mut all_origins = BTreeSet::new();
                for e in elems {
                    all_origins.extend(self.check_expr_with_holder(e, false, holder));
                }
                all_origins
            }
            ExprKind::ArrayRepeat { value, .. } => self.check_expr_with_holder(value, false, holder),
            ExprKind::Index { base, index } => {
                let elem_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                if !in_place_ctx && !elem_ty.is_copy() {
                    let through_ref = matches!(
                        self.classify_place(expr),
                        PlaceOrigin::ThroughIndex { through_ref: true }
                    );
                    let msg = if through_ref {
                        format!(
                            "cannot move non-Copy element of type `{}` out of borrowed array view",
                            elem_ty
                        )
                    } else {
                        format!(
                            "cannot move non-Copy element of type `{}` out of array",
                            elem_ty
                        )
                    };
                    self.errors.push(
                        Diagnostic::error("E0313", msg, expr.span).with_note(
                            "borrow the element with `&...` instead of moving out of an indexed array",
                            None,
                        ),
                    );
                }
                let base_origins = self.check_expr(base, true);
                self.check_expr(index, false);
                if self.type_contains_ref(&elem_ty) {
                    if !in_place_ctx {
                        if let Some(holder_name) = holder {
                            if !elem_ty.is_copy() {
                                if let Some(root) = root_place_name(expr) {
                                    self.transfer_borrows_holder(&root, holder_name);
                                }
                            } else {
                                self.register_shared_borrows_for_origins(
                                    &base_origins,
                                    holder_name,
                                    expr.span,
                                );
                            }
                        }
                    }
                    base_origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::UnsafeBlock(block) | ExprKind::BlockExpr(block) => {
                self.check_block(block, false, holder)
            }
            ExprKind::Move(inner) => self.check_expr_with_holder(inner, false, holder),
            ExprKind::MutArg(inner) => {
                self.check_expr(inner, true);
                BTreeSet::new()
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.check_method_call_with_holder(expr, receiver, method, args, holder),
            ExprKind::PathCall { path, args, .. } => {
                let resolved_callee = if path.len() >= 2 {
                    let mangled = format!("{}__{}", path[path.len() - 2], path[path.len() - 1]);
                    if self.typed.functions.contains_key(&mangled) {
                        Some(mangled)
                    } else if let Some(last) = path.last() {
                        if self.typed.functions.contains_key(last) {
                            Some(last.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    path.last()
                        .filter(|last| self.typed.functions.contains_key(*last))
                        .cloned()
                };
                if let Some(callee) = resolved_callee {
                    return self.check_call_with_holder(&callee, args, holder);
                }
                let expr_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let returns_ref = self.type_contains_ref(&expr_ty);
                let mut all_origins = BTreeSet::new();
                for a in args {
                    let ao = self.check_expr_with_holder(
                        a,
                        false,
                        if returns_ref { holder } else { None },
                    );
                    if returns_ref {
                        all_origins.extend(ao);
                    }
                }
                all_origins
            }
            ExprKind::Tuple(elems) => {
                let mut all_origins = BTreeSet::new();
                for e in elems {
                    all_origins.extend(self.check_expr_with_holder(e, false, holder));
                }
                all_origins
            }
            ExprKind::TupleIndex { base, index } => {
                let elem_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let base_origins = if !in_place_ctx {
                    let is_move = !elem_ty.is_copy();
                    match self.classify_place(expr) {
                        PlaceOrigin::ThroughRef => {
                            if is_move {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0313",
                                        format!(
                                            "cannot move non-Copy tuple element `.{}` of type `{}` out of borrowed view",
                                            index, elem_ty
                                        ),
                                        expr.span,
                                    )
                                    .with_note(
                                        "borrow the element with `&...` instead of moving it out of a `view`",
                                        None,
                                    ),
                                );
                            }
                            self.check_expr(base, true)
                        }
                        PlaceOrigin::ThroughIndex { through_ref } => {
                            if is_move {
                                let msg = if through_ref {
                                    format!(
                                        "cannot move non-Copy tuple element `.{}` of type `{}` out of borrowed array view",
                                        index, elem_ty
                                    )
                                } else {
                                    format!(
                                        "cannot move non-Copy tuple element `.{}` of type `{}` out of indexed array",
                                        index, elem_ty
                                    )
                                };
                                self.errors.push(
                                    Diagnostic::error("E0313", msg, expr.span).with_note(
                                        "borrow the element with `&...` instead of moving out of an indexed array",
                                        None,
                                    ),
                                );
                            }
                            self.check_expr(base, true)
                        }
                        PlaceOrigin::Owned { root, path } => {
                            let o = self
                                .find_var(&root)
                                .map(|(_, info)| info.origins.clone())
                                .unwrap_or_default();
                            self.check_owned_place_access(&root, &path, is_move, expr.span);
                            o
                        }
                        PlaceOrigin::Other => self.check_expr(base, true),
                    }
                } else {
                    self.check_expr(base, true)
                };
                if self.type_contains_ref(&elem_ty) {
                    if !in_place_ctx {
                        if let Some(holder_name) = holder {
                            if !elem_ty.is_copy() {
                                if let Some(root) = root_place_name(expr) {
                                    self.transfer_borrows_holder(&root, holder_name);
                                }
                            } else {
                                self.register_shared_borrows_for_origins(
                                    &base_origins,
                                    holder_name,
                                    expr.span,
                                );
                            }
                        }
                    }
                    base_origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::Range { start, end, .. } => {
                self.check_expr(start, false);
                self.check_expr(end, false);
                BTreeSet::new()
            }
            ExprKind::Closure { params, body } => {
                let param_tys: Vec<Type> = match self.expr_types.get(&expr.key()) {
                    Some(Type::Closure { params: pts, .. })
                    | Some(Type::FnPtr { params: pts, .. }) => pts.clone(),
                    _ => Vec::new(),
                };
                let mut bound_names: HashSet<String> =
                    params.iter().map(|(n, _)| n.clone()).collect();
                let mut capture_modes: BTreeMap<String, BorrowKind> = BTreeMap::new();
                self.collect_closure_capture_modes(body, &mut bound_names, &mut capture_modes);

                let err_count_before_body = self.errors.len();
                self.scopes.push(HashMap::new());
                let scope_depth = self.scopes.len() - 1;
                for (i, (pname, _)) in params.iter().enumerate() {
                    let pty = param_tys.get(i).cloned().unwrap_or(Type::Unit);
                    let mut origins = BTreeSet::new();
                    if self.type_contains_ref(&pty) {
                        origins.insert(Origin::Param {
                            name: pname.clone(),
                            is_arena: is_arena_type(&pty),
                        });
                    }
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(
                            pname.clone(),
                            VarInfo {
                                mutable: false,
                                is_arena: is_arena_type(&pty),
                                ty: pty,
                                state: VarState::Initialized,
                                moved_paths: BTreeMap::new(),
                                borrows: Vec::new(),
                                origins,
                                scope_depth,
                                is_local: true,
                                decl_span: expr.span,
                            },
                        );
                    }
                }
                self.check_expr(body, false);
                let closure_vars: Vec<String> = self
                    .scopes
                    .last()
                    .map(|s| s.keys().cloned().collect())
                    .unwrap_or_default();
                self.scopes.pop();
                for vname in closure_vars {
                    self.release_borrows_held_by(&vname);
                }

                let mut cap_origins = BTreeSet::new();
                let borrow_holder = holder
                    .map(|s| s.to_string())
                    .or_else(|| Some(format!("__closure_borrow_{}", expr.id)));
                for (cap_name, cap_kind) in capture_modes {
                    let cap_meta = self.find_var(&cap_name).map(|(_, info)| {
                        let has_conflict = match cap_kind {
                            BorrowKind::Mut => !info.borrows.is_empty(),
                            BorrowKind::Shared => {
                                info.borrows.iter().any(|b| b.kind == BorrowKind::Mut)
                            }
                        };
                        (info.state.clone(), has_conflict)
                    });
                    if let Some((VarState::Initialized, has_conflict)) = cap_meta {
                        cap_origins.extend(self.origins_for_place_borrow(&cap_name));
                        if !has_conflict || self.errors.len() == err_count_before_body {
                            self.record_borrow(
                                &cap_name,
                                &[],
                                None,
                                cap_kind,
                                borrow_holder.clone(),
                                expr.span,
                            );
                        }
                    }
                }
                if holder.is_none() {
                    if let Some(ref bh) = borrow_holder {
                        self.release_borrows_held_by(bh);
                    }
                }
                cap_origins
            }
            ExprKind::Match { scrutinee, arms } => {
                let scrut_ty = self
                    .expr_types
                    .get(&scrutinee.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let scrut_origins = self.check_expr(scrutinee, true);
                let saved = self.scopes.clone();
                let mut merged: Option<Vec<HashMap<String, VarInfo>>> = None;
                let mut all_origins = BTreeSet::new();
                for (arm_idx, arm) in arms.iter().enumerate() {
                    self.scopes = saved.clone();
                    self.scopes.push(HashMap::new());
                    let mut ref_binders = Vec::new();
                    self.bind_pattern_vars(
                        &arm.pat,
                        &scrut_ty,
                        arm.pat.span,
                        &scrut_origins,
                        &mut ref_binders,
                    );
                    let binds_non_copy = self
                        .scopes
                        .last()
                        .is_some_and(|s| s.values().any(|info| !info.ty.is_copy()));
                    if binds_non_copy {
                        let arm_scope = self.scopes.pop().unwrap();
                        let place_origin = if matches!(scrut_ty, Type::Ref { .. })
                            && !matches!(arm.pat.kind, PatternKind::Binding { .. })
                        {
                            PlaceOrigin::ThroughRef
                        } else {
                            self.classify_place(scrutinee)
                        };
                        match place_origin {
                            PlaceOrigin::Owned { root, path } => {
                                self.check_owned_place_access(&root, &path, true, arm.pat.span);
                            }
                            PlaceOrigin::ThroughRef => {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0313",
                                        format!(
                                            "cannot move non-Copy value of type `{}` out of borrowed view",
                                            scrut_ty
                                        ),
                                        arm.pat.span,
                                    )
                                    .with_note(
                                        "borrow the value as `view T` instead of moving out of a dereferenced view",
                                        None,
                                    ),
                                );
                            }
                            PlaceOrigin::ThroughIndex { through_ref } => {
                                let msg = if through_ref {
                                    format!(
                                        "cannot move non-Copy value of type `{}` out of borrowed array view",
                                        scrut_ty
                                    )
                                } else {
                                    format!(
                                        "cannot move non-Copy value of type `{}` out of indexed array",
                                        scrut_ty
                                    )
                                };
                                self.errors.push(
                                    Diagnostic::error("E0313", msg, arm.pat.span).with_note(
                                        "borrow the element with `&...` instead of moving out of an indexed array",
                                        None,
                                    ),
                                );
                            }
                            PlaceOrigin::Other => {}
                        }
                        self.scopes.push(arm_scope);
                    }
                    for (bname, _) in &ref_binders {
                        self.register_shared_borrows_for_origins(
                            &scrut_origins,
                            bname,
                            arm.pat.span,
                        );
                    }
                    if let Some(g) = &arm.guard {
                        self.check_expr(g, false);
                    }
                    let arm_holder = holder.map(|_| {
                        format!(
                            "__match_arm_{}_{}_{}",
                            self.scopes.len(),
                            expr.id,
                            arm_idx
                        )
                    });
                    let arm_origins =
                        self.check_expr_with_holder(&arm.body, false, arm_holder.as_deref());
                    let arm_diverges = expr_diverges(&arm.body);
                    let arm_vars: Vec<String> = self
                        .scopes
                        .last()
                        .map(|s| s.keys().cloned().collect())
                        .unwrap_or_default();
                    self.scopes.pop();
                    for vname in arm_vars {
                        self.release_borrows_held_by(&vname);
                    }
                    if let (Some(ah), Some(h)) = (arm_holder.as_deref(), holder) {
                        self.transfer_borrows_holder(ah, h);
                    }
                    if !arm_diverges {
                        all_origins.extend(arm_origins);
                        merged = Some(match merged {
                            None => self.scopes.clone(),
                            Some(prev) => merge_branch_states(prev, self.scopes.clone()),
                        });
                    }
                }
                if let Some(m) = merged {
                    self.scopes = m;
                } else {
                    self.scopes = saved;
                }
                all_origins
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                self.check_expr(cond, false);
                let saved = self.scopes.clone();
                let mut origins = self.check_block(then_block, false, holder);
                let after_then = self.scopes.clone();
                let then_diverges = block_diverges(then_block);
                if let Some(eb) = else_branch {
                    self.scopes = saved.clone();
                    let else_origins = self.check_expr_with_holder(eb, false, holder);
                    let after_else = self.scopes.clone();
                    let else_diverges = expr_diverges(eb);
                    match (then_diverges, else_diverges) {
                        (true, true) => {
                            origins = BTreeSet::new();
                            self.scopes = saved;
                        }
                        (true, false) => {
                            origins = else_origins;
                            self.scopes = after_else;
                        }
                        (false, true) => {
                            self.scopes = after_then;
                        }
                        (false, false) => {
                            origins.extend(else_origins);
                            self.scopes = merge_branch_states(after_then, after_else);
                        }
                    }
                } else if then_diverges {
                    origins = BTreeSet::new();
                    self.scopes = saved;
                } else {
                    self.scopes = merge_branch_states(after_then, saved);
                }
                origins
            }
            ExprKind::LoopExpr(body) => {
                let loop_holder =
                    format!("__loop_val_{}_{}", expr.id, self.loop_value_stack.len());
                let entry_depth = self.scopes.len();
                self.loop_value_stack.push(Some(LoopValueFrame {
                    holder: loop_holder,
                    entry_depth,
                    origins: BTreeSet::new(),
                    borrows: Vec::new(),
                }));
                self.check_loop_fixpoint("loop", expr.span, |this, _| {
                    this.check_block(body, false, None);
                });
                let frame = self.loop_value_stack.pop().flatten();
                if let Some(frame) = frame {
                    if let Some(outer_holder) = holder {
                        for (var_name, mut borrow) in frame.borrows {
                            borrow.holder = Some(outer_holder.to_string());
                            if let Some(info) = self.find_var_mut(&var_name) {
                                if !info.borrows.contains(&borrow) {
                                    info.borrows.push(borrow);
                                }
                            }
                        }
                    }
                    frame.origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            } => {
                let saved = self.scopes.clone();
                let mut origins = self.check_block(try_block, false, holder);
                let after_try = self.scopes.clone();
                self.scopes = saved;
                self.scopes.push(HashMap::new());
                let empty_origins = BTreeSet::new();
                let mut ref_binders = Vec::new();
                let catch_err_ty = self
                    .typed
                    .try_catch_err_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                self.bind_pattern_vars(
                    catch_pat,
                    &catch_err_ty,
                    catch_pat.span,
                    &empty_origins,
                    &mut ref_binders,
                );
                let catch_origins = self.check_block(catch_block, false, holder);
                self.scopes.pop();
                let after_catch = self.scopes.clone();
                self.scopes = merge_branch_states(after_try, after_catch);
                origins.extend(catch_origins);
                origins
            }
            ExprKind::Provide { bindings, body } => {
                let depth = self.provide_depth;
                self.provide_depth += 1;
                let mut holders = Vec::new();
                for (idx, (_, be)) in bindings.iter().enumerate() {
                    let h = format!("__provide_handler_{}_{}", depth, idx);
                    self.check_expr_for_binding(be, Some(&h));
                    holders.push(h);
                }
                let body_origins = self.check_block(body, false, holder);
                self.provide_depth = depth;
                for h in holders {
                    self.release_borrows_held_by(&h);
                }
                body_origins
            }
            ExprKind::TryOp(inner) => self.check_expr_with_holder(inner, false, holder),
        }
    }
}
