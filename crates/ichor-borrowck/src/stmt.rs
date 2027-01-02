use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ichor_ast::{Block, ExprKind, FnDef, ParamMode, PatternKind, Stmt, StmtKind};
use ichor_span::{Diagnostic, Span};
use ichor_typeck::Type;

use crate::cfg::{
    block_diverges, collect_expr_uses, compute_last_uses, iter_elem_type, merge_branch_states,
};
use crate::types::{
    is_arena_type, ActiveBorrow, BorrowChecker, Origin, VarInfo, VarState,
};

impl<'a> BorrowChecker<'a> {
    pub(crate) fn check_fn(&mut self, f: &FnDef) {
        if let Some(sig) = self.typed.functions.get(&f.name) {
            for (idx, (name, mutable, ty)) in sig.params.iter().enumerate() {
                let is_arena = is_arena_type(ty);
                let mut origins = BTreeSet::new();
                if self.type_contains_ref(ty) {
                    origins.insert(Origin::Param {
                        name: name.clone(),
                        is_arena,
                    });
                }
                let param_span = f
                    .params
                    .get(idx)
                    .map(|p| p.span)
                    .unwrap_or(f.span);
                self.scopes[0].insert(
                    name.clone(),
                    VarInfo {
                        mutable: *mutable,
                        ty: ty.clone(),
                        state: VarState::Initialized,
                        moved_paths: BTreeMap::new(),
                        borrows: Vec::new(),
                        origins,
                        scope_depth: 0,
                        is_local: false,
                        is_arena,
                        decl_span: param_span,
                    },
                );
            }
        } else {
            // Method inside an `impl` block (not in top-level `typed.functions`)
            for p in &f.params {
                self.scopes[0].insert(
                    p.name.clone(),
                    VarInfo {
                        mutable: p.mutable || p.mode == ParamMode::Mut,
                        ty: Type::Unit,
                        state: VarState::Initialized,
                        moved_paths: BTreeMap::new(),
                        borrows: Vec::new(),
                        origins: BTreeSet::new(),
                        scope_depth: 0,
                        is_local: false,
                        is_arena: false,
                        decl_span: p.span,
                    },
                );
            }
        }
        self.check_block(&f.body, true, None);
    }

    pub(crate) fn check_block(
        &mut self,
        block: &Block,
        is_fn_body: bool,
        holder: Option<&str>,
    ) -> BTreeSet<Origin> {
        self.scopes.push(HashMap::new());

        // Compute last-use statement index per variable name in this block (NLL-lite)
        let last_uses = compute_last_uses(block);

        for (idx, stmt) in block.stmts.iter().enumerate() {
            self.check_stmt(stmt);

            // Release borrows held by local references whose last use is <= idx,
            // ONLY if no other live reborrow currently borrows that local reference.
            let mut released_any = true;
            while released_any {
                released_any = false;
                let expired: Vec<String> = self
                    .scopes
                    .last()
                    .map(|s| {
                        s.iter()
                            .filter_map(|(name, info)| {
                                if !info.origins.is_empty() && info.borrows.is_empty() {
                                    let last = last_uses.get(name).copied().unwrap_or(0);
                                    if last <= idx && self.has_borrows_held_by(name) {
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
                    released_any = true;
                }
            }
        }

        // Use a fresh inner holder when evaluating the tail expression so that
        // popping this block's scope cannot accidentally release borrows promoted
        // to an outer holder that shares a shadowed variable name.
        let inner_holder = holder.map(|_| format!("__block_res_{}_{}", self.scopes.len(), block.span.start));
        let tail_origins = if let Some(tail) = &block.tail_expr {
            let origins = self.check_expr_with_holder(tail, false, inner_holder.as_deref());
            if is_fn_body {
                self.check_escaping_return(tail, &origins);
            }
            origins
        } else {
            BTreeSet::new()
        };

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

        if let (Some(ih), Some(h)) = (inner_holder.as_deref(), holder) {
            self.transfer_borrows_holder(ih, h);
        }

        tail_origins
    }

    pub(crate) fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                init,
                ..
            } => {
                let ty = self.expr_types
                    .get(&init.key())
                    .cloned()
                    .unwrap_or(Type::Unit);

                // Check init and infer origins (binding active borrows to `name`)
                let origins = self.check_expr_for_binding(init, Some(name));
                let scope_depth = self.scopes.len() - 1;
                self.check_scope_escape(name, scope_depth, &origins, init.span);
                let is_arena = is_arena_type(&ty);

                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        VarInfo {
                            mutable: *mutable,
                            ty,
                            state: VarState::Initialized,
                            moved_paths: BTreeMap::new(),
                            borrows: Vec::new(),
                            origins,
                            scope_depth,
                            is_local: true,
                            is_arena,
                            decl_span: stmt.span,
                        },
                    );
                }
            }
            StmtKind::LetPat { pat, init, .. } => {
                let ty = self
                    .expr_types
                    .get(&init.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let scope_depth = self.scopes.len().saturating_sub(1);
                if let (PatternKind::Tuple(pats), ExprKind::Tuple(elems)) = (&pat.kind, &init.kind)
                {
                    if pats.len() == elems.len() {
                        let elem_tys: Vec<Type> = match &ty {
                            Type::Tuple(ts) => ts.clone(),
                            _ => vec![Type::Unit; pats.len()],
                        };
                        let mut elem_holders = Vec::with_capacity(elems.len());
                        let mut elem_results = Vec::with_capacity(elems.len());
                        for (idx, elem) in elems.iter().enumerate() {
                            let h = format!("__let_pat_{}_{}_{}", scope_depth, stmt.span.start, idx);
                            let origins = self.check_expr_with_holder(elem, false, Some(&h));
                            elem_holders.push(h);
                            elem_results.push(origins);
                        }
                        for (idx, (p, elem_origins)) in
                            pats.iter().zip(elem_results.iter()).enumerate()
                        {
                            let ety = elem_tys
                                .get(idx)
                                .cloned()
                                .or_else(|| self.expr_types.get(&elems[idx].key()).cloned())
                                .unwrap_or(Type::Unit);
                            let mut ref_binders = Vec::new();
                            self.bind_pattern_vars(
                                p,
                                &ety,
                                stmt.span,
                                elem_origins,
                                &mut ref_binders,
                            );
                            let eh = &elem_holders[idx];
                            for (bname, is_non_copy) in &ref_binders {
                                self.check_scope_escape(
                                    bname,
                                    scope_depth,
                                    elem_origins,
                                    elems[idx].span,
                                );
                                self.clone_borrows_holder(eh, bname);
                                if !is_non_copy {
                                    self.register_shared_borrows_for_origins(
                                        elem_origins,
                                        bname,
                                        stmt.span,
                                    );
                                }
                            }
                        }
                        for h in elem_holders {
                            self.release_borrows_held_by(&h);
                        }
                        return;
                    }
                }

                let init_holder = format!("__let_pat_{}_{}", scope_depth, stmt.span.start);
                let init_origins = self.check_expr_with_holder(init, false, Some(&init_holder));
                let mut ref_binders = Vec::new();
                self.bind_pattern_vars(pat, &ty, stmt.span, &init_origins, &mut ref_binders);
                for (bname, is_non_copy) in &ref_binders {
                    self.check_scope_escape(bname, scope_depth, &init_origins, init.span);
                    self.clone_borrows_holder(&init_holder, bname);
                    if !is_non_copy {
                        self.register_shared_borrows_for_origins(
                            &init_origins,
                            bname,
                            stmt.span,
                        );
                    }
                }
                self.release_borrows_held_by(&init_holder);
            }
            StmtKind::Assign { target, value } => {
                // If assigning to a simple variable `target`, check for scope/arena escape
                // and update its inferred origins + active borrow ownership.
                if let ExprKind::Ident(target_name) = &target.kind {
                    let target_meta = self
                        .find_var(target_name)
                        .map(|(_, info)| (info.ty.clone(), info.scope_depth, info.mutable));

                    let is_ref_target = target_meta
                        .as_ref()
                        .map(|(ty, _, _)| self.type_contains_ref(ty))
                        .unwrap_or(false);

                    if is_ref_target {
                        let (_, target_depth, _) = target_meta.unwrap();
                        // Release previous borrows held by `target_name` only if `value` does not depend on `target_name`
                        let mut value_uses = HashSet::new();
                        collect_expr_uses(value, &mut value_uses);
                        let self_referential = value_uses.contains(target_name);
                        if !self_referential {
                            self.release_borrows_held_by(target_name);
                        }
                        let new_origins =
                            self.check_expr_for_binding(value, Some(target_name));
                        self.check_assign_target(target, stmt.span);
                        self.check_scope_escape(
                            target_name,
                            target_depth,
                            &new_origins,
                            value.span,
                        );
                        if let Some(info) = self.find_var_mut(target_name) {
                            info.origins = new_origins;
                        }
                        return;
                    }
                }

                // Check for borrowed reference escaping into a global `static` / `static mut`
                if let ExprKind::Ident(target_name) = &target.kind {
                    if self.typed.statics.contains_key(target_name) {
                        let val_ty = self.expr_types
                            .get(&value.key())
                            .cloned()
                            .unwrap_or(Type::Unit);
                        let val_origins = self.check_expr(value, false);
                        let has_non_static_origin = val_origins
                            .iter()
                            .any(|o| !matches!(o, Origin::Static { .. }));
                        if has_non_static_origin
                            || (self.type_contains_ref(&val_ty) && val_origins.is_empty())
                        {
                            self.emit_static_escape_error(target_name, &val_origins, value.span);
                        }
                        self.check_assign_target(target, stmt.span);
                        return;
                    }
                }

                // Indirect assignments (`*out = ...`, `s.r = ...`, `arr[i] = ...`):
                // enforce global static escape checks, scope escape checks, and propagate origins.
                if matches!(
                    target.kind,
                    ExprKind::Deref(_)
                        | ExprKind::FieldAccess { .. }
                        | ExprKind::TupleIndex { .. }
                        | ExprKind::Index { .. }
                ) {
                    let target_ty = self
                        .expr_types
                        .get(&target.key())
                        .cloned()
                        .unwrap_or(Type::Unit);
                    let val_ty = self
                        .expr_types
                        .get(&value.key())
                        .cloned()
                        .unwrap_or(Type::Unit);
                    let resolved = self.resolve_indirect_assign_target(target);
                    if let Some(static_name) = resolved.static_target {
                        let new_origins = self.check_expr(value, false);
                        self.check_assign_target(target, stmt.span);
                        let has_non_static_origin = new_origins
                            .iter()
                            .any(|o| !matches!(o, Origin::Static { .. }));
                        if has_non_static_origin
                            || ((self.type_contains_ref(&target_ty)
                                || self.type_contains_ref(&val_ty))
                                && new_origins.is_empty())
                        {
                            self.emit_static_escape_error(&static_name, &new_origins, value.span);
                        }
                        return;
                    }
                    if self.type_contains_ref(&target_ty) || self.type_contains_ref(&val_ty) {
                        let new_origins =
                            self.check_expr_for_binding(value, resolved.holder.as_deref());
                        self.check_assign_target(target, stmt.span);
                        self.check_scope_escape(
                            &resolved.label,
                            resolved.target_depth,
                            &new_origins,
                            value.span,
                        );
                        for lname in resolved.local_targets {
                            if let Some(info) = self.find_var_mut(&lname) {
                                info.origins.extend(new_origins.iter().cloned());
                            }
                        }
                        return;
                    }
                }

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

                self.check_block(then_block, false, None);
                let after_then = self.scopes.clone();
                let then_diverges = block_diverges(then_block);

                if let Some(eb) = else_block {
                    self.scopes = saved_scopes.clone();
                    self.check_block(eb, false, None);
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
                self.loop_value_stack.push(None);
                self.check_loop_fixpoint("while", stmt.span, |this, iter| {
                    if iter > 0 {
                        this.check_expr(cond, false);
                    }
                    this.check_block(body, false, None);
                });
                self.loop_value_stack.pop();
            }
            StmtKind::For { pat, iter, body } => {
                let iter_holder = format!(
                    "__for_iter_{}_{}_{}",
                    self.scopes.len(),
                    self.loop_value_stack.len(),
                    stmt.span.start
                );
                let iter_origins = self.check_expr_with_holder(iter, false, Some(&iter_holder));
                let iter_ty = self
                    .expr_types
                    .get(&iter.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let elem_ty = iter_elem_type(&iter_ty);
                self.loop_value_stack.push(None);
                self.check_loop_fixpoint("for", stmt.span, |this, _| {
                    this.scopes.push(HashMap::new());
                    let mut ref_binders = Vec::new();
                    this.bind_pattern_vars(pat, &elem_ty, pat.span, &iter_origins, &mut ref_binders);
                    for (bname, _) in &ref_binders {
                        this.register_shared_borrows_for_origins(&iter_origins, bname, pat.span);
                    }
                    this.check_block(body, false, None);
                    let loop_vars: Vec<String> = this
                        .scopes
                        .last()
                        .map(|s| s.keys().cloned().collect())
                        .unwrap_or_default();
                    this.scopes.pop();
                    for vname in loop_vars {
                        this.release_borrows_held_by(&vname);
                    }
                });
                self.loop_value_stack.pop();
                self.release_borrows_held_by(&iter_holder);
            }
            StmtKind::Loop { body } => {
                self.loop_value_stack.push(None);
                self.check_loop_fixpoint("loop", stmt.span, |this, _| {
                    this.check_block(body, false, None);
                });
                self.loop_value_stack.pop();
            }
            StmtKind::Scope { body } => {
                let scope_entry_depth = self.scopes.len().saturating_sub(1);
                let scope_holder = format!("__scope_tasks_{}", self.concurrency_scopes.len());
                self.concurrency_scopes
                    .push((scope_holder.clone(), scope_entry_depth));
                self.check_block(body, false, None);
                self.concurrency_scopes.pop();
                self.release_borrows_held_by(&scope_holder);
            }
            StmtKind::Return(opt_expr) => {
                if let Some(e) = opt_expr {
                    let origins = self.check_expr(e, false);
                    self.check_escaping_return(e, &origins);
                }
            }
            StmtKind::BreakVal(opt_expr) => {
                if let Some(e) = opt_expr {
                    let active_frame = self
                        .loop_value_stack
                        .last()
                        .and_then(|f| f.as_ref().map(|frame| (frame.holder.clone(), frame.entry_depth)));
                    if let Some((loop_holder, entry_depth)) = active_frame {
                        let origins = self.check_expr_with_holder(e, false, Some(&loop_holder));
                        let mut captured_borrows: Vec<(String, ActiveBorrow)> = Vec::new();
                        for (scope_idx, scope) in self.scopes.iter_mut().enumerate() {
                            for (var_name, info) in scope.iter_mut() {
                                let mut kept = Vec::with_capacity(info.borrows.len());
                                for b in info.borrows.drain(..) {
                                    if b.holder.as_deref() == Some(loop_holder.as_str()) {
                                        if scope_idx < entry_depth {
                                            captured_borrows.push((var_name.clone(), b));
                                        }
                                    } else {
                                        kept.push(b);
                                    }
                                }
                                info.borrows = kept;
                            }
                        }
                        if let Some(Some(frame)) = self.loop_value_stack.last_mut() {
                            frame.origins.extend(origins);
                            for entry in captured_borrows {
                                if !frame.borrows.contains(&entry) {
                                    frame.borrows.push(entry);
                                }
                            }
                        }
                    } else {
                        self.check_expr(e, false);
                    }
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }

    fn emit_static_escape_error(
        &mut self,
        static_name: &str,
        val_origins: &BTreeSet<Origin>,
        value_span: Span,
    ) {
        let mut diag = Diagnostic::error(
            "E0604",
            format!(
                "borrowed reference cannot escape into global static `{}`",
                static_name
            ),
            value_span,
        )
        .with_primary_label("reference escapes into global static here")
        .with_note(
            "references borrowed on the stack or inside a `scope` block cannot be stored in global `static` variables",
            None,
        );
        if let Some(origin) = val_origins
            .iter()
            .find(|o| !matches!(o, Origin::Static { .. }))
        {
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
