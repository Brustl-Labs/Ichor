use ichor_ast::{Expr, ExprKind};
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{receiver_has_immutable_ref, Type};

use crate::cfg::root_place_name;
use crate::types::{
    format_place_path, paths_overlap, ActiveBorrow, BorrowChecker, BorrowKind, Origin, PlaceOrigin,
    PlaceProj, VarState,
};

impl<'a> BorrowChecker<'a> {
    pub(crate) fn resolve_indirect_assign_target(
        &self,
        target: &Expr,
    ) -> (String, usize, Vec<String>, Option<String>) {
        match &target.kind {
            ExprKind::Deref(inner) => {
                let inner_ty = self
                    .expr_types
                    .get(&inner.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                match inner_ty {
                    Type::Ref { .. } => {
                        let ptr_origins = self.place_origins(inner);
                        let label = format!(
                            "*{}",
                            root_place_name(inner).unwrap_or_else(|| "ref".to_string())
                        );
                        if !ptr_origins.is_empty() {
                            let target_depth = ptr_origins
                                .iter()
                                .map(|o| o.scope_depth())
                                .min()
                                .unwrap_or(0);
                            let local_targets: Vec<String> = ptr_origins
                                .iter()
                                .filter_map(|o| match o {
                                    Origin::Local { name, .. } | Origin::Arena { name, .. } => {
                                        Some(name.clone())
                                    }
                                    Origin::Param { .. } => None,
                                })
                                .collect();
                            let holder = local_targets
                                .first()
                                .cloned()
                                .or_else(|| root_place_name(inner));
                            (label, target_depth, local_targets, holder)
                        } else {
                            let holder = root_place_name(inner);
                            (label, 0, Vec::new(), holder)
                        }
                    }
                    Type::RawPtr { .. } => {
                        let label = format!(
                            "*{}",
                            root_place_name(inner).unwrap_or_else(|| "ptr".to_string())
                        );
                        (label, 0, Vec::new(), root_place_name(inner))
                    }
                    _ => self.resolve_indirect_assign_target(inner),
                }
            }
            ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => {
                let base_ty = self
                    .expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                if matches!(base_ty, Type::Ref { .. }) {
                    let ptr_origins = self.place_origins(base);
                    let label = root_place_name(base).unwrap_or_else(|| "ref".to_string());
                    if !ptr_origins.is_empty() {
                        let target_depth = ptr_origins
                            .iter()
                            .map(|o| o.scope_depth())
                            .min()
                            .unwrap_or(0);
                        let local_targets: Vec<String> = ptr_origins
                            .iter()
                            .filter_map(|o| match o {
                                Origin::Local { name, .. } | Origin::Arena { name, .. } => {
                                    Some(name.clone())
                                }
                                Origin::Param { .. } => None,
                            })
                            .collect();
                        let holder = local_targets
                            .first()
                            .cloned()
                            .or_else(|| root_place_name(base));
                        (label, target_depth, local_targets, holder)
                    } else {
                        (label, 0, Vec::new(), root_place_name(base))
                    }
                } else {
                    self.resolve_indirect_assign_target(base)
                }
            }
            ExprKind::Ident(name) => {
                if let Some((_, info)) = self.find_var(name) {
                    let depth = if !info.is_local { 0 } else { info.scope_depth };
                    let local_targets = if info.is_local {
                        vec![name.clone()]
                    } else {
                        Vec::new()
                    };
                    (name.clone(), depth, local_targets, Some(name.clone()))
                } else {
                    (name.clone(), 0, Vec::new(), Some(name.clone()))
                }
            }
            _ => ("<target>".to_string(), 0, Vec::new(), None),
        }
    }

    pub(crate) fn check_write_borrow_conflict(&mut self, root: &str, target_path: &[PlaceProj], span: Span) {
        let err = self.find_var(root).and_then(|(_, info)| {
            info.borrows
                .iter()
                .find(|b| paths_overlap(&b.path, target_path))
                .map(|b| {
                    Diagnostic::error(
                        "E0307",
                        format!("cannot mutate `{}` because it is borrowed", root),
                        span,
                    )
                    .with_note("borrow occurs here", Some(b.span))
                })
        });
        if let Some(e) = err {
            self.errors.push(e);
        }
    }

    pub(crate) fn check_assign_target(&mut self, target: &Expr, span: Span) {
        match &target.kind {
            ExprKind::Ident(name) => {
                let mut err = None;
                if let Some(info) = self.find_var_mut(name) {
                    if !info.mutable {
                        err = Some(Diagnostic::error(
                            "E0302",
                            format!("cannot assign twice to immutable variable `{}`", name),
                            target.span,
                        ));
                    } else if let Some(b) = info.borrows.first() {
                        err = Some(
                            Diagnostic::error(
                                "E0307",
                                format!("cannot assign to `{}` because it is borrowed", name),
                                target.span,
                            )
                            .with_note("borrow occurs here", Some(b.span)),
                        );
                    } else {
                        // Re-initialization restores Initialized state for whole variable and all sub-places
                        info.state = VarState::Initialized;
                        info.moved_paths.clear();
                    }
                }
                if let Some(e) = err {
                    self.errors.push(e);
                }
            }
            ExprKind::Deref(inner) => {
                let inner_ty = self.expr_types
                    .get(&inner.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                match inner_ty {
                    Type::Ref { mutable: false, .. } => {
                        self.errors.push(Diagnostic::error(
                            "E0304",
                            "cannot assign through immutable reference `view T` (`&T`)",
                            target.span,
                        ));
                    }
                    Type::RawPtr { mutable: false, .. } => {
                        self.errors.push(Diagnostic::error(
                            "E0304",
                            "cannot assign through immutable raw pointer `*const T`",
                            target.span,
                        ));
                    }
                    Type::Box(_) => {
                        if let Some(root) = root_place_name(inner) {
                            let target_path = self.owned_place_path(target);
                            let can_mut = self.find_var(&root).map(|(_, info)| {
                                info.mutable
                                    || matches!(info.ty, Type::Ref { mutable: true, .. })
                            });
                            match can_mut {
                                Some(false) => {
                                    self.errors.push(Diagnostic::error(
                                        "E0302",
                                        format!(
                                            "cannot mutate contents of immutable variable `{}`",
                                            root
                                        ),
                                        target.span,
                                    ));
                                }
                                Some(true) => {
                                    self.check_write_borrow_conflict(&root, &target_path, span);
                                }
                                None => {}
                            }
                        }
                        if let PlaceOrigin::Owned { root, path } = self.classify_place(target) {
                            self.restore_assigned_place(&root, &path, target.span);
                        }
                    }
                    Type::Ref { mutable: true, .. } => {
                        if let Some(root) = root_place_name(inner) {
                            let target_path = self.owned_place_path(target);
                            self.check_write_borrow_conflict(&root, &target_path, span);
                        }
                    }
                    _ => {}
                }
                self.check_expr(inner, true);
            }
            ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => {
                if let ExprKind::Index { index, .. } = &target.kind {
                    self.check_expr(index, false);
                }
                let base_ty = self.expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                if matches!(base_ty, Type::Ref { mutable: false, .. }) {
                    self.errors.push(Diagnostic::error(
                        "E0304",
                        "cannot mutate through immutable reference `view T` (`&T`)",
                        target.span,
                    ));
                } else if let Some(root) = root_place_name(base) {
                    let target_path = self.owned_place_path(target);
                    let is_mut_ref_base = matches!(base_ty, Type::Ref { mutable: true, .. });
                    let can_mut = self.find_var(&root).map(|(_, info)| {
                        is_mut_ref_base
                            || info.mutable
                            || matches!(info.ty, Type::Ref { mutable: true, .. })
                    });
                    match can_mut {
                        Some(false) => {
                            self.errors.push(Diagnostic::error(
                                "E0302",
                                format!("cannot mutate immutable variable `{}`", root),
                                target.span,
                            ));
                        }
                        Some(true) => {
                            self.check_write_borrow_conflict(&root, &target_path, span);
                        }
                        None => {}
                    }
                }
                if matches!(
                    target.kind,
                    ExprKind::FieldAccess { .. } | ExprKind::TupleIndex { .. }
                ) {
                    if let PlaceOrigin::Owned { root, path } = self.classify_place(target) {
                        self.restore_assigned_place(&root, &path, target.span);
                    }
                }
                self.check_expr(base, true);
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0302",
                    "invalid assignment target",
                    target.span,
                ));
            }
        }
    }

    pub(crate) fn classify_place(&self, expr: &Expr) -> PlaceOrigin {
        match &expr.kind {
            ExprKind::Ident(name) => PlaceOrigin::Owned {
                root: name.clone(),
                path: Vec::new(),
            },
            ExprKind::Deref(inner) => {
                let inner_ty = self
                    .expr_types
                    .get(&inner.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                match inner_ty {
                    Type::Ref { .. } => PlaceOrigin::ThroughRef,
                    Type::RawPtr { .. } => PlaceOrigin::Other,
                    Type::Box(_) => match self.classify_place(inner) {
                        PlaceOrigin::Owned { root, mut path } => {
                            path.push(PlaceProj::Deref);
                            PlaceOrigin::Owned { root, path }
                        }
                        other => other,
                    },
                    _ => PlaceOrigin::Other,
                }
            }
            ExprKind::FieldAccess { base, field } => {
                let base_ty = self
                    .expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                match base_ty {
                    Type::Ref { .. } => PlaceOrigin::ThroughRef,
                    Type::RawPtr { .. } => PlaceOrigin::Other,
                    Type::Box(_) => match self.classify_place(base) {
                        PlaceOrigin::Owned { root, mut path } => {
                            path.push(PlaceProj::Deref);
                            path.push(PlaceProj::Field(field.clone()));
                            PlaceOrigin::Owned { root, path }
                        }
                        other => other,
                    },
                    Type::Struct(_) => match self.classify_place(base) {
                        PlaceOrigin::Owned { root, mut path } => {
                            path.push(PlaceProj::Field(field.clone()));
                            PlaceOrigin::Owned { root, path }
                        }
                        other => other,
                    },
                    _ => PlaceOrigin::Other,
                }
            }
            ExprKind::TupleIndex { base, index } => {
                let base_ty = self
                    .expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                match base_ty {
                    Type::Ref { .. } => PlaceOrigin::ThroughRef,
                    Type::RawPtr { .. } => PlaceOrigin::Other,
                    Type::Box(_) => match self.classify_place(base) {
                        PlaceOrigin::Owned { root, mut path } => {
                            path.push(PlaceProj::Deref);
                            path.push(PlaceProj::TupleIndex(*index));
                            PlaceOrigin::Owned { root, path }
                        }
                        other => other,
                    },
                    Type::Tuple(_) => match self.classify_place(base) {
                        PlaceOrigin::Owned { root, mut path } => {
                            path.push(PlaceProj::TupleIndex(*index));
                            PlaceOrigin::Owned { root, path }
                        }
                        other => other,
                    },
                    _ => PlaceOrigin::Other,
                }
            }
            ExprKind::Index { base, .. } => {
                let base_ty = self
                    .expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let through_ref = matches!(base_ty, Type::Ref { .. })
                    || matches!(
                        self.classify_place(base),
                        PlaceOrigin::ThroughRef | PlaceOrigin::ThroughIndex { through_ref: true }
                    );
                PlaceOrigin::ThroughIndex { through_ref }
            }
            _ => PlaceOrigin::Other,
        }
    }

    pub(crate) fn owned_place_path(&self, expr: &Expr) -> Vec<PlaceProj> {
        match self.classify_place(expr) {
            PlaceOrigin::Owned { path, .. } => path,
            _ => Vec::new(),
        }
    }

    pub(crate) fn restore_assigned_place(&mut self, root: &str, path: &[PlaceProj], span: Span) {
        let mut err = None;
        if let Some(info) = self.find_var_mut(root) {
            if info.state == VarState::Initialized {
                // Check if any strict prefix of `path` is moved (e.g. assigning `*b.inner` when `b` payload was moved).
                let strict_prefix_moved = info
                    .moved_paths
                    .iter()
                    .find(|(mp, _)| mp.len() < path.len() && path.starts_with(mp));
                if let Some((mp, mstate)) = strict_prefix_moved {
                    let (mspan, msg_kind) = match mstate {
                        VarState::Moved(s) => (*s, "moved"),
                        VarState::MaybeMoved(s) => (*s, "possibly moved"),
                        VarState::Initialized => unreachable!(),
                    };
                    let place_str = format_place_path(root, mp);
                    err = Some(
                        Diagnostic::error(
                            "E0301",
                            format!("use of {} value `{}`", msg_kind, place_str),
                            span,
                        )
                        .with_primary_label("assignment through moved place here")
                        .with_secondary_span(mspan, "value moved here")
                        .with_note("value moved here", Some(mspan)),
                    );
                } else {
                    // Re-initializing `path` restores `path` and any sub-paths under it.
                    info.moved_paths.retain(|k, _| !k.starts_with(path));
                }
            }
        }
        if let Some(e) = err {
            self.errors.push(e);
        }
    }

    pub(crate) fn check_owned_place_access(
        &mut self,
        root: &str,
        path: &[PlaceProj],
        is_move: bool,
        span: Span,
    ) {
        let mut err = None;
        if let Some(info) = self.find_var_mut(root) {
            match info.state {
                VarState::Moved(mspan) => {
                    err = Some(
                        Diagnostic::error(
                            "E0301",
                            format!("use of moved value `{}`", root),
                            span,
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
                            format!("use of possibly moved value `{}`", root),
                            span,
                        )
                        .with_primary_label("value used here after possible move")
                        .with_secondary_span(mspan, "value may have been moved here")
                        .with_note("value may have been moved here", Some(mspan)),
                    );
                }
                VarState::Initialized => {
                    if let Some((mp, mstate)) = info
                        .moved_paths
                        .iter()
                        .find(|(mp, _)| paths_overlap(mp, path))
                    {
                        let (mspan, maybe) = match mstate {
                            VarState::Moved(s) => (*s, false),
                            VarState::MaybeMoved(s) => (*s, true),
                            VarState::Initialized => unreachable!(),
                        };
                        let place_str = format_place_path(root, path);
                        let moved_str = format_place_path(root, mp);
                        let headline = if mp.len() > path.len() {
                            if maybe {
                                format!("use of possibly partially moved value `{}`", place_str)
                            } else {
                                format!("use of partially moved value `{}`", place_str)
                            }
                        } else if maybe {
                            format!("use of possibly moved value `{}`", place_str)
                        } else {
                            format!("use of moved value `{}`", place_str)
                        };
                        let note_text = if maybe {
                            format!("`{}` may have been moved here", moved_str)
                        } else {
                            format!("`{}` moved here", moved_str)
                        };
                        err = Some(
                            Diagnostic::error("E0301", headline, span)
                                .with_primary_label("value used here after move")
                                .with_secondary_span(mspan, note_text.clone())
                                .with_note(note_text, Some(mspan)),
                        );
                    } else if is_move {
                        if let Some(b) = info
                            .borrows
                            .iter()
                            .find(|b| paths_overlap(&b.path, path))
                        {
                            let place_str = format_place_path(root, path);
                            err = Some(
                                Diagnostic::error(
                                    "E0308",
                                    format!(
                                        "cannot move out of `{}` because `{}` is borrowed",
                                        place_str, root
                                    ),
                                    span,
                                )
                                .with_note("borrow occurs here", Some(b.span)),
                            );
                        } else if path.is_empty() {
                            info.state = VarState::Moved(span);
                            info.moved_paths.clear();
                        } else {
                            info.moved_paths.insert(path.to_vec(), VarState::Moved(span));
                        }
                    } else if let Some(b) = info
                        .borrows
                        .iter()
                        .find(|b| b.kind == BorrowKind::Mut && paths_overlap(&b.path, path))
                    {
                        err = Some(
                            Diagnostic::error(
                                "E0306",
                                format!(
                                    "cannot use `{}` because it was mutably borrowed",
                                    root
                                ),
                                span,
                            )
                            .with_note("mutable borrow occurs here", Some(b.span)),
                        );
                    }
                }
            }
        }
        if let Some(e) = err {
            self.errors.push(e);
        }
    }

    pub(crate) fn check_mut_borrow_pointee(&self, place: &Expr) -> Result<(), (&'static str, String)> {
        match &place.kind {
            ExprKind::Deref(inner) => match self.expr_types.get(&inner.key()) {
                Some(Type::Ref { mutable: false, .. }) => Err((
                    "E0304",
                    "cannot borrow as mutable through immutable reference `view T` (`&T`)"
                        .to_string(),
                )),
                Some(Type::RawPtr { mutable: false, .. }) => Err((
                    "E0304",
                    "cannot borrow as mutable through immutable raw pointer `*const T`".to_string(),
                )),
                Some(Type::Ref { mutable: true, .. }) => {
                    if matches!(inner.kind, ExprKind::Ident(_)) {
                        Ok(())
                    } else {
                        self.check_mut_borrow_pointee(inner)
                    }
                }
                Some(Type::RawPtr { mutable: true, .. }) => Ok(()),
                Some(Type::Box(_)) => self.check_mut_borrow_pointee(inner),
                _ => Ok(()),
            },
            ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => match self.expr_types.get(&base.key()) {
                Some(Type::Ref { mutable: false, .. }) => Err((
                    "E0304",
                    "cannot borrow as mutable through immutable reference `view T` (`&T`)"
                        .to_string(),
                )),
                Some(Type::RawPtr { mutable: false, .. }) => Err((
                    "E0304",
                    "cannot borrow as mutable through immutable raw pointer `*const T`".to_string(),
                )),
                Some(Type::Ref { mutable: true, .. }) => {
                    if matches!(base.kind, ExprKind::Ident(_)) {
                        Ok(())
                    } else {
                        self.check_mut_borrow_pointee(base)
                    }
                }
                _ => self.check_mut_borrow_pointee(base),
            },
            ExprKind::Ident(name) => {
                if let Some((_, info)) = self.find_var(name) {
                    if !info.mutable {
                        return Err((
                            "E0303",
                            format!(
                                "cannot borrow `{}` as mutable, as it is not declared as mutable",
                                name
                            ),
                        ));
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub(crate) fn check_no_immutable_ref_in_chain(&self, expr: &Expr) -> Result<(), (&'static str, String)> {
        if let Some(ty) = self.expr_types.get(&expr.key()) {
            if receiver_has_immutable_ref(ty) {
                return Err((
                    "E0304",
                    format!(
                        "cannot borrow as mutable through immutable reference `{}`",
                        ty
                    ),
                ));
            }
            if matches!(ty, Type::RawPtr { mutable: false, .. }) {
                return Err((
                    "E0304",
                    "cannot borrow as mutable through immutable raw pointer `*const T`".to_string(),
                ));
            }
        }
        match &expr.kind {
            ExprKind::Deref(base)
            | ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => self.check_no_immutable_ref_in_chain(base),
            _ => Ok(()),
        }
    }

    pub(crate) fn check_mut_receiver_access(&self, receiver: &Expr) -> Result<(), (&'static str, String)> {
        if let Some(recv_ty) = self.expr_types.get(&receiver.key()) {
            if receiver_has_immutable_ref(recv_ty) {
                return Err((
                    "E0304",
                    format!("cannot mutate through immutable reference `{}`", recv_ty),
                ));
            }
            if matches!(recv_ty, Type::RawPtr { mutable: false, .. }) {
                return Err((
                    "E0304",
                    "cannot mutate through immutable raw pointer `*const T`".to_string(),
                ));
            }
            if matches!(recv_ty, Type::Ref { mutable: true, .. }) {
                return match &receiver.kind {
                    ExprKind::Ident(_) => Ok(()),
                    ExprKind::FieldAccess { base, .. }
                    | ExprKind::TupleIndex { base, .. }
                    | ExprKind::Index { base, .. }
                    | ExprKind::Deref(base) => self.check_no_immutable_ref_in_chain(base),
                    _ => Ok(()),
                };
            }
        }
        self.check_mut_borrow_pointee(receiver)
    }

    pub(crate) fn record_method_receiver_borrow(
        &mut self,
        target: &str,
        path: &[PlaceProj],
        receiver: &Expr,
        kind: BorrowKind,
        holder: Option<String>,
        span: Span,
    ) {
        self.record_borrow_inner(target, path, Some(receiver), true, kind, holder, span);
    }

    pub(crate) fn record_borrow(
        &mut self,
        target: &str,
        path: &[PlaceProj],
        place: Option<&Expr>,
        kind: BorrowKind,
        holder: Option<String>,
        span: Span,
    ) {
        self.record_borrow_inner(target, path, place, false, kind, holder, span);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_borrow_inner(
        &mut self,
        target: &str,
        path: &[PlaceProj],
        place: Option<&Expr>,
        is_method_receiver: bool,
        kind: BorrowKind,
        holder: Option<String>,
        span: Span,
    ) {
        let mut_pointee_err = if kind == BorrowKind::Mut {
            if is_method_receiver {
                place.and_then(|p| self.check_mut_receiver_access(p).err())
            } else {
                place.and_then(|p| self.check_mut_borrow_pointee(p).err())
            }
        } else {
            None
        };
        let mut err = None;
        if let Some(info) = self.find_var_mut(target) {
            match info.state {
                VarState::Moved(mspan) | VarState::MaybeMoved(mspan) => {
                    err = Some(
                        Diagnostic::error(
                            "E0301",
                            format!("borrow of moved value `{}`", target),
                            span,
                        )
                        .with_note("value moved here", Some(mspan)),
                    );
                }
                VarState::Initialized => {
                    if let Some((mp, mstate)) = info
                        .moved_paths
                        .iter()
                        .find(|(mp, _)| paths_overlap(mp, path))
                    {
                        let mspan = match mstate {
                            VarState::Moved(s) | VarState::MaybeMoved(s) => *s,
                            VarState::Initialized => unreachable!(),
                        };
                        let place_str = format_place_path(target, path);
                        let msg = if mp.len() > path.len() {
                            format!("borrow of partially moved value `{}`", place_str)
                        } else {
                            format!("borrow of moved value `{}`", place_str)
                        };
                        err = Some(
                            Diagnostic::error("E0301", msg, span)
                                .with_note("value moved here", Some(mspan)),
                        );
                    } else if let Some((code, msg)) = mut_pointee_err {
                        err = Some(Diagnostic::error(code, msg, span));
                    } else {
                        let can_mut = place.is_some()
                            || info.mutable
                            || matches!(info.ty, Type::Ref { mutable: true, .. });
                        if kind == BorrowKind::Mut && !can_mut {
                            err = Some(Diagnostic::error(
                                "E0303",
                                format!(
                                    "cannot borrow `{}` as mutable, as it is not declared as mutable",
                                    target
                                ),
                                span,
                            ));
                        } else if kind == BorrowKind::Mut {
                            if let Some(prev) = info
                                .borrows
                                .iter()
                                .find(|b| paths_overlap(&b.path, path))
                            {
                                err = Some(
                                    Diagnostic::error(
                                        "E0305",
                                        format!(
                                            "cannot borrow `{}` as mutable because it is already borrowed",
                                            target
                                        ),
                                        span,
                                    )
                                    .with_note("previous borrow occurs here", Some(prev.span)),
                                );
                            } else {
                                info.borrows.push(ActiveBorrow {
                                    kind,
                                    path: path.to_vec(),
                                    holder,
                                    span,
                                });
                            }
                        } else if let Some(prev) = info
                            .borrows
                            .iter()
                            .find(|b| b.kind == BorrowKind::Mut && paths_overlap(&b.path, path))
                        {
                            err = Some(
                                Diagnostic::error(
                                    "E0306",
                                    format!(
                                        "cannot borrow `{}` as immutable because it is also borrowed as mutable",
                                        target
                                    ),
                                    span,
                                )
                                .with_note("mutable borrow occurs here", Some(prev.span)),
                            );
                        } else {
                            info.borrows.push(ActiveBorrow {
                                kind,
                                path: path.to_vec(),
                                holder,
                                span,
                            });
                        }
                    }
                }
            }
        }
        if let Some(e) = err {
            self.errors.push(e);
        }
    }
}
