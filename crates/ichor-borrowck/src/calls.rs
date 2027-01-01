use std::collections::BTreeSet;

use ichor_ast::{Expr, ExprKind, ParamMode};
use ichor_span::Diagnostic;
use ichor_typeck::{ReceiverMode, Type};

use crate::cfg::{is_const_literal, root_place_name};
use crate::types::{ActiveBorrow, BorrowChecker, BorrowKind, Origin};

impl<'a> BorrowChecker<'a> {
    pub(crate) fn check_expr_for_binding(&mut self, expr: &Expr, holder: Option<&str>) -> BTreeSet<Origin> {
        self.check_expr_with_holder(expr, false, holder)
    }

    pub(crate) fn check_call_with_holder(
        &mut self,
        callee: &str,
        args: &[Expr],
        holder: Option<&str>,
    ) -> BTreeSet<Origin> {
        if matches!(
            callee,
            "size_of" | "align_of" | "offset_of" | "fn_addr" | "async_frame_size"
        ) {
            return BTreeSet::new();
        }
        if callee == "spawn_scoped" {
            if let Some(arg) = args.get(1) {
                let scope_entry = self.concurrency_scopes.last().cloned();
                let scope_holder = scope_entry.as_ref().map(|(h, _)| h.clone());
                let scope_entry_depth = scope_entry.as_ref().map(|(_, d)| *d);
                let arg_ty = self
                    .expr_types
                    .get(&arg.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                if let ExprKind::Borrow {
                    mutable,
                    expr: inner,
                } = &arg.kind
                {
                    if let Some(name) = root_place_name(inner) {
                        if let Some(max_depth) = scope_entry_depth {
                            let origins = self.origins_for_place_borrow(&name);
                            for origin in &origins {
                                if origin.scope_depth() > max_depth {
                                    let mut diag = Diagnostic::error(
                                        "E0604",
                                        format!(
                                            "borrowed value `{}` does not live long enough for enclosing `scope` block in `spawn_scoped`",
                                            origin.name()
                                        ),
                                        arg.span,
                                    )
                                    .with_primary_label("borrowed local may be dropped before `scope` joins")
                                    .with_note(
                                        "declare borrowed data outside the `scope { ... }` block so it outlives all scoped tasks",
                                        None,
                                    );
                                    if let Some(dspan) = origin.decl_span() {
                                        diag = diag.with_secondary_span(
                                            dspan,
                                            format!("`{}` declared in inner block here", origin.name()),
                                        );
                                    }
                                    self.errors.push(diag);
                                }
                            }
                        }
                        if *mutable {
                            if let Some((_, info)) = self.find_var(&name) {
                                if let Some(prev) = info.borrows.iter().find(|b| {
                                    b.holder
                                        .as_deref()
                                        .map(|h| h.starts_with("__scope_tasks_"))
                                        .unwrap_or(false)
                                }) {
                                    let prev_span = prev.span;
                                    self.errors.push(
                                        Diagnostic::error(
                                            "E0606",
                                            format!(
                                                "cannot pass mutable reference `&mut {}` to multiple concurrent tasks in `scope`",
                                                name
                                            ),
                                            arg.span,
                                        )
                                        .with_primary_label(format!("second concurrent mutable borrow of `{}`", name))
                                        .with_secondary_span(prev_span, "first concurrent task borrow occurs here")
                                        .with_note(
                                            "wrap shared mutable state in `Mutex`, `RwLock`, or `AtomicI64` before sharing across concurrent tasks",
                                            None,
                                        ),
                                    );
                                    return BTreeSet::new();
                                }
                            }
                        }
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
                            scope_holder,
                            arg.span,
                        );
                    }
                } else {
                    let is_mut = matches!(arg_ty, Type::Ref { mutable: true, .. });
                    let origins = self.check_expr(arg, false);
                    if let Some(max_depth) = scope_entry_depth {
                        for origin in &origins {
                            if origin.scope_depth() > max_depth {
                                let mut diag = Diagnostic::error(
                                    "E0604",
                                    format!(
                                        "borrowed value `{}` does not live long enough for enclosing `scope` block in `spawn_scoped`",
                                        origin.name()
                                    ),
                                    arg.span,
                                )
                                .with_primary_label("borrowed local may be dropped before `scope` joins")
                                .with_note(
                                    "declare borrowed data outside the `scope { ... }` block so it outlives all scoped tasks",
                                    None,
                                );
                                if let Some(dspan) = origin.decl_span() {
                                    diag = diag.with_secondary_span(
                                        dspan,
                                        format!("`{}` declared in inner block here", origin.name()),
                                    );
                                }
                                self.errors.push(diag);
                            }
                        }
                    }
                    if let Some(sh) = scope_holder {
                        for origin in &origins {
                            if let Some(info) = self.find_var_mut(origin.name()) {
                                if is_mut
                                    && info.borrows.iter().any(|b| {
                                        b.holder
                                            .as_deref()
                                            .map(|h| h.starts_with("__scope_tasks_"))
                                            .unwrap_or(false)
                                    })
                                {
                                    self.errors.push(
                                        Diagnostic::error(
                                            "E0606",
                                            format!(
                                                "cannot share mutable reference to `{}` across concurrent tasks in `scope`",
                                                origin.name()
                                            ),
                                            arg.span,
                                        )
                                        .with_note(
                                            "wrap shared mutable state in `Mutex`, `RwLock`, or `AtomicI64`",
                                            None,
                                        ),
                                    );
                                } else {
                                    info.borrows.push(ActiveBorrow {
                                        kind: if is_mut {
                                            BorrowKind::Mut
                                        } else {
                                            BorrowKind::Shared
                                        },
                                        path: Vec::new(),
                                        holder: Some(sh.clone()),
                                        span: arg.span,
                                    });
                                }
                            }
                        }
                    }
                }
            }
            return BTreeSet::new();
        }
        if callee == "spawn_detached" {
            if let Some(arg) = args.get(1) {
                let arg_ty = self.expr_types
                    .get(&arg.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let origins = self.check_expr(arg, false);
                if self.type_contains_ref(&arg_ty) || !origins.is_empty() {
                    let mut diag = Diagnostic::error(
                        "E0604",
                        "borrowed reference cannot escape into detached task `spawn_detached`: detached thread may outlive the borrowed value",
                        arg.span,
                    )
                    .with_primary_label("borrowed reference escapes scope here")
                    .with_note(
                        "use `scope { spawn_scoped(...); }` to borrow stack data safely across tasks, or move an owned `Send` value into `spawn_detached`",
                        None,
                    );
                    if let Some(origin) = origins.iter().next() {
                        if let Some(dspan) = origin.decl_span() {
                            diag = diag.with_secondary_span(
                                dspan,
                                format!("borrowed from `{}` declared here", origin.name()),
                            );
                        }
                    }
                    self.errors.push(diag);
                }
            }
            return BTreeSet::new();
        }
        if callee == "chan_send" {
            if let Some(ch_arg) = args.first() {
                if let ExprKind::Borrow {
                    mutable,
                    expr: inner,
                } = &ch_arg.kind
                {
                    if let Some(name) = root_place_name(inner) {
                        let h = format!("__call_borrow_{}", ch_arg.id);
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
                            ch_arg.span,
                        );
                        self.release_borrows_held_by(&h);
                    }
                } else {
                    self.check_expr(ch_arg, false);
                }
            }
            if let Some(val_arg) = args.get(1) {
                let val_ty = self.expr_types
                    .get(&val_arg.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let origins = self.check_expr(val_arg, false);
                if self.type_contains_ref(&val_ty) || !origins.is_empty() {
                    let mut diag = Diagnostic::error(
                        "E0604",
                        "borrowed reference cannot escape through channel `chan_send`: receiver may outlive the borrowed value",
                        val_arg.span,
                    )
                    .with_primary_label("borrowed reference escapes through channel here")
                    .with_note(
                        "transfer owned `Send` values over channels instead of stack-borrowed references",
                        None,
                    );
                    if let Some(origin) = origins.iter().next() {
                        if let Some(dspan) = origin.decl_span() {
                            diag = diag.with_secondary_span(
                                dspan,
                                format!("borrowed from `{}` declared here", origin.name()),
                            );
                        }
                    }
                    self.errors.push(diag);
                }
            }
            return BTreeSet::new();
        }
        let sig = self.typed.functions.get(callee).cloned();
        let (returns_ref, param_tys) = if let Some(s) = sig.as_ref() {
            (
                self.type_contains_ref(&s.return_type),
                s.params.iter().map(|(_, _, t)| t.clone()).collect(),
            )
        } else if let Some((_, info)) = self.find_var(callee) {
            if let Type::FnPtr { params, ret, .. } | Type::Closure { params, ret, .. } = &info.ty {
                (self.type_contains_ref(ret), params.clone())
            } else {
                (false, Vec::new())
            }
        } else {
            (false, Vec::new())
        };
        let param_modes: Option<Vec<ParamMode>> = self
            .param_modes
            .and_then(|pm| pm.get(callee))
            .cloned();
        let reborrow_first = matches!(callee, "simd_store" | "simd_store_masked");

        let mut temp_holders: Vec<(String, bool)> = Vec::new();
        let mut returned_origins = BTreeSet::new();

        self.check_call_args_with_holder(
            args,
            &param_tys,
            param_modes.as_deref(),
            returns_ref,
            reborrow_first,
            &mut temp_holders,
            &mut returned_origins,
        );

        self.finalize_call_temp_holders(temp_holders, holder);
        returned_origins
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_call_args_with_holder(
        &mut self,
        args: &[Expr],
        param_tys: &[Type],
        _param_modes: Option<&[ParamMode]>,
        returns_ref: bool,
        reborrow_first: bool,
        temp_holders: &mut Vec<(String, bool)>,
        returned_origins: &mut BTreeSet<Origin>,
    ) {
        for (idx, arg) in args.iter().enumerate() {
            let param_is_ref = param_tys
                .get(idx)
                .map(|t| self.type_contains_ref(t))
                .unwrap_or(false);
            let contributes_to_return = returns_ref && param_is_ref;

            if let ExprKind::Borrow {
                mutable,
                expr: inner,
            } = &arg.kind
            {
                if let Some(name) = root_place_name(inner) {
                    if contributes_to_return {
                        returned_origins.extend(self.origins_for_place_borrow(&name));
                    }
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
                    temp_holders.push((h, contributes_to_return));
                } else {
                    self.check_expr(inner, false);
                    if contributes_to_return && (*mutable || !is_const_literal(inner)) {
                        returned_origins.extend(self.temporary_origin(arg.span));
                    }
                }
            } else if let ExprKind::MutArg(inner) = &arg.kind {
                if let Some(name) = root_place_name(inner) {
                    if contributes_to_return {
                        returned_origins.extend(self.origins_for_place_borrow(&name));
                    }
                    let h = format!("__call_borrow_{}", arg.id);
                    let path = self.owned_place_path(inner);
                    self.record_borrow(
                        &name,
                        &path,
                        Some(inner),
                        BorrowKind::Mut,
                        Some(h.clone()),
                        arg.span,
                    );
                    temp_holders.push((h, contributes_to_return));
                } else {
                    self.check_expr(inner, true);
                }
            } else if let ExprKind::Move(inner) = &arg.kind {
                let h = format!("__call_borrow_{}", arg.id);
                let arg_origins = self.check_expr_with_holder(inner, false, Some(&h));
                if contributes_to_return {
                    returned_origins.extend(arg_origins);
                }
                temp_holders.push((h, contributes_to_return));
            } else if reborrow_first && idx == 0 {
                self.check_expr(arg, true);
                if let Some(name) = root_place_name(arg) {
                    let h = format!("__call_borrow_{}", arg.id);
                    let path = self.owned_place_path(arg);
                    self.record_borrow(
                        &name,
                        &path,
                        None,
                        BorrowKind::Mut,
                        Some(h.clone()),
                        arg.span,
                    );
                    temp_holders.push((h, false));
                }
            } else {
                let h = format!("__call_borrow_{}", arg.id);
                let arg_origins = self.check_expr_with_holder(arg, false, Some(&h));
                if contributes_to_return {
                    returned_origins.extend(arg_origins);
                }
                temp_holders.push((h, contributes_to_return));
            }
        }
    }

    pub(crate) fn finalize_call_temp_holders(
        &mut self,
        temp_holders: Vec<(String, bool)>,
        holder: Option<&str>,
    ) {
        for (h, contributes) in temp_holders {
            if contributes {
                if let Some(holder_name) = holder {
                    // Promote the temporary call borrow to the receiving view variable
                    // so the borrowed owner (e.g. local or arena) stays locked while the
                    // returned view is live.
                    self.transfer_borrows_holder(&h, holder_name);
                    continue;
                }
            }
            self.release_borrows_held_by(&h);
        }
    }

    pub(crate) fn check_method_call_with_holder(
        &mut self,
        expr: &Expr,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        holder: Option<&str>,
    ) -> BTreeSet<Origin> {
        let resolution = self
            .typed
            .method_resolutions
            .get(&expr.key())
            .cloned()
            .or_else(|| {
                let recv_ty = self.expr_types.get(&receiver.key())?;
                let base_ty = match recv_ty {
                    Type::Ref { inner, .. } | Type::Box(inner) => inner.as_ref(),
                    other => other,
                };
                let tname = match base_ty {
                    Type::Struct(n) | Type::Enum(n) | Type::Generic { name: n, .. } => n.as_str(),
                    _ => return None,
                };
                let mangled = format!("{}__{}", tname, method);
                let sig = self.typed.functions.get(&mangled)?;
                let autoref = sig.params.first().and_then(|(_, _, pty)| match pty {
                    Type::Ref { mutable, .. } if !matches!(recv_ty, Type::Ref { .. }) => {
                        Some(*mutable)
                    }
                    _ => None,
                });
                Some((mangled, autoref))
            });
        if let Some((mangled, autoref)) = resolution {
            let sig = self.typed.functions.get(&mangled).cloned();
            let returns_ref = sig
                .as_ref()
                .map(|s| self.type_contains_ref(&s.return_type))
                .unwrap_or_else(|| {
                    self.expr_types
                        .get(&expr.key())
                        .is_some_and(|t| self.type_contains_ref(t))
                });
            let self_param_ty = sig
                .as_ref()
                .and_then(|s| s.params.first())
                .map(|(_, _, t)| t.clone());
            let self_is_ref = autoref.is_some()
                || self_param_ty
                    .as_ref()
                    .is_some_and(|t| self.type_contains_ref(t));
            let self_contributes = returns_ref && self_is_ref;

            let mut temp_holders: Vec<(String, bool)> = Vec::new();
            let mut returned_origins = BTreeSet::new();
            let recv_h = format!("__method_recv_{}", expr.id);

            if let Some(is_mut) = autoref {
                if let Some(name) = root_place_name(receiver) {
                    if self_contributes {
                        returned_origins.extend(self.origins_for_place_borrow(&name));
                    }
                    let path = self.owned_place_path(receiver);
                    self.record_method_receiver_borrow(
                        &name,
                        &path,
                        receiver,
                        if is_mut {
                            BorrowKind::Mut
                        } else {
                            BorrowKind::Shared
                        },
                        Some(recv_h.clone()),
                        expr.span,
                    );
                    temp_holders.push((recv_h, self_contributes));
                } else {
                    if is_mut {
                        if let Err((code, msg)) = self.check_mut_receiver_access(receiver) {
                            self.errors.push(Diagnostic::error(code, msg, expr.span));
                        }
                    }
                    let recv_origins = self.check_expr_with_holder(receiver, false, Some(&recv_h));
                    if self_contributes {
                        if !recv_origins.is_empty() {
                            returned_origins.extend(recv_origins);
                        } else if is_mut || !is_const_literal(receiver) {
                            returned_origins.extend(self.temporary_origin(receiver.span));
                        }
                    }
                    temp_holders.push((recv_h, self_contributes));
                }
            } else if let Some(Type::Ref {
                mutable: self_mut, ..
            }) = self_param_ty
            {
                if let Some(name) = root_place_name(receiver) {
                    if self_contributes {
                        returned_origins.extend(self.origins_for_place_borrow(&name));
                    }
                    let path = self.owned_place_path(receiver);
                    self.record_method_receiver_borrow(
                        &name,
                        &path,
                        receiver,
                        if self_mut {
                            BorrowKind::Mut
                        } else {
                            BorrowKind::Shared
                        },
                        Some(recv_h.clone()),
                        expr.span,
                    );
                    temp_holders.push((recv_h, self_contributes));
                } else {
                    if self_mut {
                        if let Err((code, msg)) = self.check_mut_receiver_access(receiver) {
                            self.errors.push(Diagnostic::error(code, msg, expr.span));
                        }
                    }
                    let recv_origins = self.check_expr_with_holder(receiver, false, Some(&recv_h));
                    if self_contributes {
                        returned_origins.extend(recv_origins);
                    }
                    temp_holders.push((recv_h, self_contributes));
                }
            } else {
                // By-value owned `self` receiver: MIR drops every non-reference parameter,
                // so check and record the receiver as a move.
                let recv_origins = self.check_expr_with_holder(receiver, false, Some(&recv_h));
                if self_contributes {
                    returned_origins.extend(recv_origins);
                }
                temp_holders.push((recv_h, self_contributes));
            }

            let non_self_param_tys: Vec<Type> = sig
                .as_ref()
                .map(|s| {
                    s.params
                        .iter()
                        .skip(1)
                        .map(|(_, _, t)| t.clone())
                        .collect()
                })
                .unwrap_or_default();
            let non_self_modes: Option<Vec<ParamMode>> = self
                .param_modes
                .and_then(|pm| pm.get(&mangled))
                .map(|m| m.iter().skip(1).copied().collect());

            self.check_call_args_with_holder(
                args,
                &non_self_param_tys,
                non_self_modes.as_deref(),
                returns_ref,
                false,
                &mut temp_holders,
                &mut returned_origins,
            );

            self.finalize_call_temp_holders(temp_holders, holder);
            return returned_origins;
        }

        // Fallback for built-in / unresolved methods without a `method_resolutions` entry.
        let recorded_mode = self.method_receiver_modes.get(&expr.key()).copied();
        let consumes = method == "into_iter" || recorded_mode == Some(ReceiverMode::Move);
        let returns_ref = self
            .expr_types
            .get(&expr.key())
            .is_some_and(|t| self.type_contains_ref(t));
        let mutates_receiver = matches!(
            method,
            "iter_mut"
                | "get_mut"
                | "push"
                | "pop"
                | "retain"
                | "insert"
                | "remove"
                | "clear"
                | "push_str"
                | "push_char"
                | "set"
                | "extend"
                | "append"
                | "truncate"
                | "reverse"
                | "sort"
                | "swap_remove"
        );
        let needs_mut = match recorded_mode {
            Some(ReceiverMode::MutRef) => true,
            Some(ReceiverMode::SharedRef | ReceiverMode::Move) => false,
            None => mutates_receiver,
        };
        let mut temp_holders: Vec<(String, bool)> = Vec::new();
        let mut returned_origins = BTreeSet::new();
        let recv_h = format!("__method_recv_{}", expr.id);

        if consumes {
            let recv_origins = self.check_expr_with_holder(receiver, false, Some(&recv_h));
            if returns_ref {
                returned_origins.extend(recv_origins);
            }
            temp_holders.push((recv_h, returns_ref));
        } else if needs_mut {
            if let Some(name) = root_place_name(receiver) {
                if returns_ref {
                    returned_origins.extend(self.origins_for_place_borrow(&name));
                }
                let path = self.owned_place_path(receiver);
                self.record_method_receiver_borrow(
                    &name,
                    &path,
                    receiver,
                    BorrowKind::Mut,
                    Some(recv_h.clone()),
                    expr.span,
                );
                temp_holders.push((recv_h, returns_ref));
            } else {
                if let Err((code, msg)) = self.check_mut_receiver_access(receiver) {
                    self.errors.push(Diagnostic::error(code, msg, expr.span));
                }
                let recv_origins = self.check_expr_with_holder(receiver, false, Some(&recv_h));
                if returns_ref {
                    returned_origins.extend(recv_origins);
                }
                temp_holders.push((recv_h, returns_ref));
            }
        } else if let Some(name) = root_place_name(receiver) {
            if returns_ref {
                returned_origins.extend(self.origins_for_place_borrow(&name));
            }
            let path = self.owned_place_path(receiver);
            self.record_borrow(
                &name,
                &path,
                None,
                BorrowKind::Shared,
                Some(recv_h.clone()),
                expr.span,
            );
            temp_holders.push((recv_h, returns_ref));
        } else {
            let recv_origins = self.check_expr_with_holder(receiver, true, Some(&recv_h));
            if returns_ref {
                returned_origins.extend(recv_origins);
            }
            temp_holders.push((recv_h, returns_ref));
        }

        for a in args {
            let h = format!("__call_borrow_{}", a.id);
            let ao = self.check_expr_with_holder(a, false, Some(&h));
            if returns_ref {
                returned_origins.extend(ao);
            }
            temp_holders.push((h, returns_ref));
        }

        self.finalize_call_temp_holders(temp_holders, holder);
        returned_origins
    }

    pub(crate) fn check_call_expr_with_holder(
        &mut self,
        expr: &Expr,
        callee: &Expr,
        args: &[Expr],
        holder: Option<&str>,
    ) -> BTreeSet<Origin> {
        // Callable struct / closure lowered via `method_resolutions`.
        if self.typed.method_resolutions.contains_key(&expr.key()) {
            return self.check_method_call_with_holder(expr, callee, "call", args, holder);
        }

        self.check_expr(callee, false);
        let callee_ty = self.expr_types.get(&callee.key()).cloned();
        if let Some(Type::FnPtr { params, ret, .. } | Type::Closure { params, ret, .. }) = callee_ty {
            let returns_ref = self.type_contains_ref(&ret);
            let mut temp_holders: Vec<(String, bool)> = Vec::new();
            let mut returned_origins = BTreeSet::new();
            self.check_call_args_with_holder(
                args,
                &params,
                None,
                returns_ref,
                false,
                &mut temp_holders,
                &mut returned_origins,
            );
            self.finalize_call_temp_holders(temp_holders, holder);
            return returned_origins;
        }

        let returns_ref = self
            .expr_types
            .get(&expr.key())
            .is_some_and(|t| self.type_contains_ref(t));
        let mut temp_holders: Vec<(String, bool)> = Vec::new();
        let mut returned_origins = BTreeSet::new();
        for arg in args {
            let h = format!("__call_borrow_{}", arg.id);
            let ao = self.check_expr_with_holder(arg, false, Some(&h));
            if returns_ref {
                returned_origins.extend(ao);
            }
            temp_holders.push((h, returns_ref));
        }
        self.finalize_call_temp_holders(temp_holders, holder);
        returned_origins
    }
}
