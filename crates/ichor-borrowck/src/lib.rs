use std::collections::{HashMap, HashSet};

use ichor_ast::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{Type, TypedProgram};

/// Verifies ownership, move semantics, mutability, aliasing XOR mutability,
/// and escaping reference safety for all functions in the program.
pub fn check_borrows(program: &Program, typed: &TypedProgram) -> Result<(), Vec<Diagnostic>> {
    check_borrows_impl(program, typed, None)
}

/// Verifies ownership and borrows only for items where `item_mask[idx]` is `true`.
pub fn check_borrows_filtered(
    program: &Program,
    typed: &TypedProgram,
    item_mask: &[bool],
) -> Vec<Diagnostic> {
    match check_borrows_impl(program, typed, Some(item_mask)) {
        Ok(()) => Vec::new(),
        Err(errs) => errs,
    }
}

fn check_borrows_impl(
    program: &Program,
    typed: &TypedProgram,
    item_mask: Option<&[bool]>,
) -> Result<(), Vec<Diagnostic>> {
    let fns: Vec<&FnDef> = program
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, it)| match it {
            Item::Function(f)
                if item_mask
                    .and_then(|m| m.get(idx).copied())
                    .unwrap_or(true) =>
            {
                Some(f)
            }
            _ => None,
        })
        .collect();

    let mut errors = Vec::new();
    if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = (fns.len() + num_threads - 1) / num_threads;
        let results: Vec<Vec<Diagnostic>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut local_errs = Vec::new();
                    for f in chunk {
                        let mut checker = BorrowChecker::new(typed);
                        checker.check_fn(f);
                        local_errs.extend(checker.errors);
                    }
                    local_errs
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for le in results {
            errors.extend(le);
        }
    } else {
        for f in fns {
            let mut checker = BorrowChecker::new(typed);
            checker.check_fn(f);
            errors.extend(checker.errors);
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VarState {
    Initialized,
    Moved(Span),
    MaybeMoved(Span),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BorrowKind {
    Shared,
    Mut,
}

#[derive(Debug, Clone)]
struct ActiveBorrow {
    kind: BorrowKind,
    holder: Option<String>,
    span: Span,
}

#[derive(Debug, Clone)]
struct VarInfo {
    mutable: bool,
    ty: Type,
    state: VarState,
    borrows: Vec<ActiveBorrow>,
    /// If this binding is a reference derived from a local variable, stores that local's name.
    origin: Option<String>,
    /// True if declared as a local variable (not a function parameter).
    is_local: bool,
}

struct BorrowChecker<'a> {
    typed: &'a TypedProgram,
    scopes: Vec<HashMap<String, VarInfo>>,
    errors: Vec<Diagnostic>,
}

impl<'a> BorrowChecker<'a> {
    fn new(typed: &'a TypedProgram) -> Self {
        Self {
            typed,
            scopes: vec![HashMap::new()],
            errors: Vec::new(),
        }
    }

    fn check_fn(&mut self, f: &FnDef) {
        if let Some(sig) = self.typed.functions.get(&f.name) {
            for (name, mutable, ty) in &sig.params {
                self.scopes[0].insert(
                    name.clone(),
                    VarInfo {
                        mutable: *mutable,
                        ty: ty.clone(),
                        state: VarState::Initialized,
                        borrows: Vec::new(),
                        origin: None,
                        is_local: false,
                    },
                );
            }
        }
        self.check_block(&f.body, true);
    }

    fn find_var(&self, name: &str) -> Option<(usize, &VarInfo)> {
        for (idx, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(info) = scope.get(name) {
                return Some((idx, info));
            }
        }
        None
    }

    fn find_var_mut(&mut self, name: &str) -> Option<&mut VarInfo> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(name) {
                return Some(info);
            }
        }
        None
    }

    fn release_borrows_held_by(&mut self, holder_name: &str) {
        for scope in &mut self.scopes {
            for info in scope.values_mut() {
                info.borrows
                    .retain(|b| b.holder.as_deref() != Some(holder_name));
            }
        }
    }

    fn check_block(&mut self, block: &Block, is_fn_body: bool) {
        self.scopes.push(HashMap::new());

        // Compute last-use statement index per variable name in this block (NLL-lite)
        let last_uses = compute_last_uses(block);
        let stmt_count = block.stmts.len();

        for (idx, stmt) in block.stmts.iter().enumerate() {
            self.check_stmt(stmt);

            // Release borrows held by local references whose last use is <= idx
            let expired: Vec<String> = self
                .scopes
                .last()
                .map(|s| {
                    s.iter()
                        .filter_map(|(name, info)| {
                            if info.origin.is_some() {
                                let last = last_uses.get(name).copied().unwrap_or(0);
                                if last <= idx {
                                    return Some(name.clone());
                                }
                            }
                            None
                        })
                        .collect()
                })
                .unwrap_or_default();
            for h in expired {
                self.release_borrows_held_by(&h);
            }
        }

        if let Some(tail) = &block.tail_expr {
            self.check_expr(tail, false);
            if is_fn_body {
                self.check_escaping_return(tail);
            }
        }

        // Release all borrows held by variables declared in this scope upon exit
        let scope_vars: Vec<String> = self
            .scopes
            .last()
            .map(|s| s.keys().cloned().collect())
            .unwrap_or_default();
        self.scopes.pop();
        for name in scope_vars {
            self.release_borrows_held_by(&name);
        }
        let _ = stmt_count;
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                init,
                ..
            } => {
                let ty = self
                    .typed
                    .expr_types
                    .get(&init.id)
                    .cloned()
                    .unwrap_or(Type::Unit);

                // Check if init creates a borrow bound to `name`
                let origin = self.check_expr_for_binding(init, Some(name));

                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        VarInfo {
                            mutable: *mutable,
                            ty,
                            state: VarState::Initialized,
                            borrows: Vec::new(),
                            origin,
                            is_local: true,
                        },
                    );
                }
            }
            StmtKind::Assign { target, value } => {
                // Evaluate RHS first
                self.check_expr(value, false);
                // Then verify LHS mutability and borrow constraints
                self.check_assign_target(target, stmt.span);
            }
            StmtKind::Expr(e) => {
                self.check_expr(e, false);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                self.check_expr(cond, false);
                let saved_scopes = self.scopes.clone();

                self.check_block(then_block, false);
                let after_then = self.scopes.clone();
                let then_diverges = block_diverges(then_block);

                if let Some(eb) = else_block {
                    self.scopes = saved_scopes.clone();
                    self.check_block(eb, false);
                    let after_else = self.scopes.clone();
                    let else_diverges = block_diverges(eb);
                    self.scopes = match (then_diverges, else_diverges) {
                        (true, true) => saved_scopes,
                        (true, false) => after_else,
                        (false, true) => after_then,
                        (false, false) => merge_branch_states(after_then, after_else),
                    };
                } else if then_diverges {
                    self.scopes = saved_scopes;
                } else {
                    self.scopes = merge_branch_states(after_then, saved_scopes);
                }
            }
            StmtKind::While { cond, body } => {
                self.check_expr(cond, false);
                let before_loop = self.scopes.clone();
                self.check_block(body, false);
                // Check a second iteration to catch moves inside loops across iterations!
                let moved_in_loop: Vec<(String, Span)> = self
                    .scopes
                    .iter()
                    .flat_map(|s| s.iter())
                    .filter_map(|(k, v)| match v.state {
                        VarState::Moved(sp) | VarState::MaybeMoved(sp) => Some((k.clone(), sp)),
                        VarState::Initialized => None,
                    })
                    .collect();
                if !moved_in_loop.is_empty() {
                    // Merge with before_loop as MaybeMoved
                    self.scopes = merge_branch_states(self.scopes.clone(), before_loop);
                }
            }
            StmtKind::Return(opt_expr) => {
                if let Some(e) = opt_expr {
                    self.check_expr(e, false);
                    self.check_escaping_return(e);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }

    fn check_escaping_return(&mut self, expr: &Expr) {
        let ty = self
            .typed
            .expr_types
            .get(&expr.id)
            .cloned()
            .unwrap_or(Type::Unit);
        if !matches!(ty, Type::Ref { .. }) {
            return;
        }
        if let Some(origin_name) = self.expr_borrow_origin(expr) {
            if let Some((_, info)) = self.find_var(&origin_name) {
                if info.is_local {
                    self.errors.push(Diagnostic::error(
                        "E0309",
                        format!(
                            "cannot return reference to local variable `{}`",
                            origin_name
                        ),
                        expr.span,
                    ));
                }
            }
        }
    }

    fn expr_borrow_origin(&self, expr: &Expr) -> Option<String> {
        match &expr.kind {
            ExprKind::Borrow { expr: inner, .. } => root_place_name(inner),
            ExprKind::Ident(name) => self.find_var(name).and_then(|(_, info)| info.origin.clone()),
            _ => None,
        }
    }

    fn check_assign_target(&mut self, target: &Expr, span: Span) {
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
                        // Re-initialization restores Initialized state
                        info.state = VarState::Initialized;
                    }
                }
                if let Some(e) = err {
                    self.errors.push(e);
                }
            }
            ExprKind::Deref(inner) => {
                let inner_ty = self
                    .typed
                    .expr_types
                    .get(&inner.id)
                    .cloned()
                    .unwrap_or(Type::Unit);
                match inner_ty {
                    Type::Ref { mutable: false, .. } => {
                        self.errors.push(Diagnostic::error(
                            "E0304",
                            "cannot assign through immutable reference `&T`",
                            target.span,
                        ));
                    }
                    Type::Box(_) => {
                        if let Some(root) = root_place_name(inner) {
                            if let Some((_, info)) = self.find_var(&root) {
                                let can_mut = info.mutable
                                    || matches!(info.ty, Type::Ref { mutable: true, .. });
                                if !can_mut {
                                    self.errors.push(Diagnostic::error(
                                        "E0302",
                                        format!(
                                            "cannot mutate contents of immutable variable `{}`",
                                            root
                                        ),
                                        target.span,
                                    ));
                                }
                            }
                        }
                    }
                    _ => {}
                }
                self.check_expr(inner, true);
            }
            ExprKind::FieldAccess { base, .. } | ExprKind::Index { base, .. } => {
                if let ExprKind::Index { index, .. } = &target.kind {
                    self.check_expr(index, false);
                }
                let base_ty = self
                    .typed
                    .expr_types
                    .get(&base.id)
                    .cloned()
                    .unwrap_or(Type::Unit);
                if matches!(base_ty, Type::Ref { mutable: false, .. }) {
                    self.errors.push(Diagnostic::error(
                        "E0304",
                        "cannot mutate through immutable reference `&T`",
                        target.span,
                    ));
                } else if let Some(root) = root_place_name(base) {
                    if !matches!(base_ty, Type::Ref { mutable: true, .. }) {
                        if let Some((_, info)) = self.find_var(&root) {
                            if !info.mutable {
                                self.errors.push(Diagnostic::error(
                                    "E0302",
                                    format!("cannot mutate immutable variable `{}`", root),
                                    target.span,
                                ));
                            } else if let Some(b) = info.borrows.first() {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0307",
                                        format!(
                                            "cannot mutate `{}` because it is borrowed",
                                            root
                                        ),
                                        span,
                                    )
                                    .with_note("borrow occurs here", Some(b.span)),
                                );
                            }
                        }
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

    fn check_expr_for_binding(&mut self, expr: &Expr, holder: Option<&str>) -> Option<String> {
        match &expr.kind {
            ExprKind::Borrow { mutable, expr: inner } => {
                let target_name = root_place_name(inner);
                if let Some(ref name) = target_name {
                    self.record_borrow(
                        name,
                        if *mutable {
                            BorrowKind::Mut
                        } else {
                            BorrowKind::Shared
                        },
                        holder.map(|s| s.to_string()),
                        expr.span,
                    );
                }
                target_name
            }
            ExprKind::Ident(name) => {
                let origin = self.find_var(name).and_then(|(_, info)| info.origin.clone());
                self.check_expr(expr, false);
                origin
            }
            _ => {
                self.check_expr(expr, false);
                None
            }
        }
    }

    fn record_borrow(
        &mut self,
        target: &str,
        kind: BorrowKind,
        holder: Option<String>,
        span: Span,
    ) {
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
                    let can_mut =
                        info.mutable || matches!(info.ty, Type::Ref { mutable: true, .. });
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
                        if let Some(prev) = info.borrows.first() {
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
                            info.borrows.push(ActiveBorrow { kind, holder, span });
                        }
                    } else if let Some(prev) = info
                        .borrows
                        .iter()
                        .find(|b| b.kind == BorrowKind::Mut)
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
                        info.borrows.push(ActiveBorrow { kind, holder, span });
                    }
                }
            }
        }
        if let Some(e) = err {
            self.errors.push(e);
        }
    }

    /// `in_place_ctx`: true when reading through a deref/field/index without moving the base.
    fn check_expr(&mut self, expr: &Expr, in_place_ctx: bool) {
        if self
            .typed
            .expr_types
            .get(&expr.id)
            .map(|t| t.is_error())
            .unwrap_or(false)
        {
            return;
        }
        match &expr.kind {
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::UnitLit
            | ExprKind::Error => {}
            ExprKind::Ident(name) => {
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
                            if !in_place_ctx && !info.ty.is_copy() {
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
                                }
                            } else if in_place_ctx {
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
                        }
                    }
                }
                if let Some(e) = err {
                    self.errors.push(e);
                }
            }
            ExprKind::Unary { expr: inner, .. } | ExprKind::Cast { expr: inner, .. } => {
                self.check_expr(inner, false);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.check_expr(lhs, false);
                self.check_expr(rhs, false);
            }
            ExprKind::Borrow { mutable, expr: inner } => {
                if let Some(name) = root_place_name(inner) {
                    let temp_holder = format!("__tmp_borrow_{}", expr.id);
                    self.record_borrow(
                        &name,
                        if *mutable {
                            BorrowKind::Mut
                        } else {
                            BorrowKind::Shared
                        },
                        Some(temp_holder),
                        expr.span,
                    );
                }
            }
            ExprKind::Deref(inner) => {
                self.check_expr(inner, true);
            }
            ExprKind::Call { callee, args } => {
                if matches!(callee.as_str(), "size_of" | "align_of" | "offset_of") {
                    return;
                }
                let reborrow_first =
                    matches!(callee.as_str(), "simd_store" | "simd_store_masked");
                let mut temp_holders = Vec::new();
                for (idx, arg) in args.iter().enumerate() {
                    if let ExprKind::Borrow { mutable, expr: inner } = &arg.kind {
                        if let Some(name) = root_place_name(inner) {
                            let h = format!("__call_borrow_{}", arg.id);
                            self.record_borrow(
                                &name,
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
                    } else if reborrow_first && idx == 0 {
                        self.check_expr(arg, true);
                        if let Some(name) = root_place_name(arg) {
                            let h = format!("__call_borrow_{}", arg.id);
                            self.record_borrow(&name, BorrowKind::Mut, Some(h.clone()), arg.span);
                            temp_holders.push(h);
                        }
                    } else {
                        self.check_expr(arg, false);
                    }
                }
                for h in temp_holders {
                    self.release_borrows_held_by(&h);
                }
            }
            ExprKind::SimdAssociatedCall { args, .. } => {
                let mut temp_holders = Vec::new();
                for arg in args {
                    if let ExprKind::Borrow { mutable, expr: inner } = &arg.kind {
                        if let Some(name) = root_place_name(inner) {
                            let h = format!("__call_borrow_{}", arg.id);
                            self.record_borrow(
                                &name,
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
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, e) in fields {
                    self.check_expr(e, false);
                }
            }
            ExprKind::FieldAccess { base, .. } => {
                self.check_expr(base, true);
            }
            ExprKind::ArrayLit(elems) => {
                for e in elems {
                    self.check_expr(e, false);
                }
            }
            ExprKind::ArrayRepeat { value, .. } => {
                self.check_expr(value, false);
            }
            ExprKind::Index { base, index } => {
                self.check_expr(base, true);
                self.check_expr(index, false);
            }
        }
    }
}

fn root_place_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(name.clone()),
        ExprKind::FieldAccess { base, .. } => root_place_name(base),
        ExprKind::Index { base, .. } => root_place_name(base),
        ExprKind::Deref(inner) => root_place_name(inner),
        _ => None,
    }
}

fn merge_branch_states(
    mut a: Vec<HashMap<String, VarInfo>>,
    b: Vec<HashMap<String, VarInfo>>,
) -> Vec<HashMap<String, VarInfo>> {
    for (scope_a, scope_b) in a.iter_mut().zip(b.iter()) {
        for (name, info_a) in scope_a.iter_mut() {
            if let Some(info_b) = scope_b.get(name) {
                info_a.state = match (&info_a.state, &info_b.state) {
                    (VarState::Initialized, VarState::Initialized) => VarState::Initialized,
                    (VarState::Moved(s), VarState::Moved(_)) => VarState::Moved(*s),
                    (VarState::Moved(s), _) | (_, VarState::Moved(s)) => VarState::MaybeMoved(*s),
                    (VarState::MaybeMoved(s), _) | (_, VarState::MaybeMoved(s)) => {
                        VarState::MaybeMoved(*s)
                    }
                };
            }
        }
    }
    a
}

fn compute_last_uses(block: &Block) -> HashMap<String, usize> {
    let mut map = HashMap::new();
    for (idx, stmt) in block.stmts.iter().enumerate() {
        let mut names = HashSet::new();
        collect_stmt_uses(stmt, &mut names);
        for n in names {
            map.insert(n, idx);
        }
    }
    if let Some(tail) = &block.tail_expr {
        let mut names = HashSet::new();
        collect_expr_uses(tail, &mut names);
        let tail_idx = block.stmts.len();
        for n in names {
            map.insert(n, tail_idx);
        }
    }
    map
}

fn collect_stmt_uses(stmt: &Stmt, out: &mut HashSet<String>) {
    match &stmt.kind {
        StmtKind::Let { init, .. } => collect_expr_uses(init, out),
        StmtKind::Assign { target, value } => {
            collect_expr_uses(target, out);
            collect_expr_uses(value, out);
        }
        StmtKind::Expr(e) => collect_expr_uses(e, out),
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            collect_expr_uses(cond, out);
            collect_block_uses(then_block, out);
            if let Some(eb) = else_block {
                collect_block_uses(eb, out);
            }
        }
        StmtKind::While { cond, body } => {
            collect_expr_uses(cond, out);
            collect_block_uses(body, out);
        }
        StmtKind::Return(opt) => {
            if let Some(e) = opt {
                collect_expr_uses(e, out);
            }
        }
        StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
    }
}

fn collect_block_uses(block: &Block, out: &mut HashSet<String>) {
    for s in &block.stmts {
        collect_stmt_uses(s, out);
    }
    if let Some(t) = &block.tail_expr {
        collect_expr_uses(t, out);
    }
}

fn collect_expr_uses(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Ident(n) => {
            out.insert(n.clone());
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Deref(e)
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::ArrayRepeat { value: e, .. } => collect_expr_uses(e, out),
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_uses(lhs, out);
            collect_expr_uses(rhs, out);
        }
        ExprKind::Call { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. }
        | ExprKind::ArrayLit(args) => {
            for a in args {
                collect_expr_uses(a, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, e) in fields {
                collect_expr_uses(e, out);
            }
        }
        ExprKind::Index { base, index } => {
            collect_expr_uses(base, out);
            collect_expr_uses(index, out);
        }
        _ => {}
    }
}

fn block_diverges(block: &Block) -> bool {
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue => return true,
            StmtKind::If {
                then_block,
                else_block: Some(eb),
                ..
            } => {
                if block_diverges(then_block) && block_diverges(eb) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
