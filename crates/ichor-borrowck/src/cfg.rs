use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ichor_ast::{Block, EnumVariantInit, Expr, ExprKind, Stmt, StmtKind};
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{ReceiverMode, Type};

use crate::patterns::collect_pattern_bound_names;
use crate::types::{BorrowChecker, BorrowKind, PlaceProj, VarInfo, VarState};

impl<'a> BorrowChecker<'a> {
    pub(crate) fn check_loop_fixpoint<F>(&mut self, loop_kind: &str, span: Span, mut step: F)
    where
        F: FnMut(&mut Self, usize),
    {
        const MAX_WHILE_FIXPOINT_ITERS: usize = 8;
        let before_loop = self.scopes.clone();
        let err_count_before = self.errors.len();
        let mut current_state = before_loop;
        let mut converged = false;

        // Run a bounded monotonic fixed-point analysis over VarState, moved_paths,
        // origins, and active borrows to catch cross-iteration use-after-move and
        // loop-carried mutable aliasing while remaining O(1) bounded per loop.
        for iter in 0..MAX_WHILE_FIXPOINT_ITERS {
            let existing_err_keys: HashSet<(&'static str, Span)> = self.errors[err_count_before..]
                .iter()
                .map(|d| (d.code, d.span))
                .collect();
            let err_mark = self.errors.len();

            self.scopes = current_state.clone();
            step(self, iter);

            if iter > 0 {
                let mut deduped = Vec::new();
                for diag in self.errors.drain(err_mark..) {
                    if !existing_err_keys.contains(&(diag.code, diag.span)) {
                        deduped.push(diag);
                    }
                }
                self.errors.extend(deduped);
            }

            let after_iter = self.scopes.clone();
            let next_state = merge_branch_states(current_state.clone(), after_iter);
            if loop_states_equal(&current_state, &next_state) {
                current_state = next_state;
                converged = true;
                break;
            }
            current_state = next_state;
        }

        if !converged {
            self.errors.push(
                Diagnostic::error(
                    "E0305",
                    format!(
                        "borrow or origin state in `{}` loop did not converge within iteration bound",
                        loop_kind
                    ),
                    span,
                )
                .with_note(
                    "simplify loop-carried reference reassignments so borrow origins stabilize",
                    None,
                ),
            );
        }

        // After the loop, `current_state` is the conservative join of 0 or more iterations.
        self.scopes = current_state;
    }

    pub(crate) fn collect_closure_capture_modes(
        &self,
        expr: &Expr,
        bound: &mut HashSet<String>,
        modes: &mut BTreeMap<String, BorrowKind>,
    ) {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if !bound.contains(name) {
                    modes.entry(name.clone()).or_insert(BorrowKind::Shared);
                }
            }
            ExprKind::Borrow { mutable, expr: inner } => {
                if *mutable {
                    if let Some(root) = root_place_name(inner) {
                        if !bound.contains(&root) {
                            modes.insert(root, BorrowKind::Mut);
                        }
                    }
                }
                self.collect_closure_capture_modes(inner, bound, modes);
            }
            ExprKind::MutArg(inner) => {
                if let Some(root) = root_place_name(inner) {
                    if !bound.contains(&root) {
                        modes.insert(root, BorrowKind::Mut);
                    }
                }
                self.collect_closure_capture_modes(inner, bound, modes);
            }
            ExprKind::Unary { expr: e, .. }
            | ExprKind::Move(e)
            | ExprKind::Deref(e)
            | ExprKind::Cast { expr: e, .. }
            | ExprKind::Await(e)
            | ExprKind::TryOp(e)
            | ExprKind::FieldAccess { base: e, .. }
            | ExprKind::TupleIndex { base: e, .. }
            | ExprKind::ArrayRepeat { value: e, .. } => {
                self.collect_closure_capture_modes(e, bound, modes);
            }
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Range {
                start: lhs,
                end: rhs,
                ..
            } => {
                self.collect_closure_capture_modes(lhs, bound, modes);
                self.collect_closure_capture_modes(rhs, bound, modes);
            }
            ExprKind::Call { callee, args, .. } => {
                if !bound.contains(callee) {
                    modes.entry(callee.clone()).or_insert(BorrowKind::Shared);
                }
                for a in args {
                    self.collect_closure_capture_modes(a, bound, modes);
                }
            }
            ExprKind::PathCall { args, .. }
            | ExprKind::SimdAssociatedCall { args, .. }
            | ExprKind::ArrayLit(args)
            | ExprKind::Tuple(args)
            | ExprKind::StringInterp { exprs: args, .. } => {
                for a in args {
                    self.collect_closure_capture_modes(a, bound, modes);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                let needs_mut = self
                    .method_receiver_modes
                    .get(&expr.key())
                    .copied()
                    == Some(ReceiverMode::MutRef)
                    || self
                        .typed
                        .method_resolutions
                        .get(&expr.key())
                        .and_then(|(_, autoref)| *autoref)
                        == Some(true);
                if needs_mut {
                    if let Some(root) = root_place_name(receiver) {
                        if !bound.contains(&root) {
                            modes.insert(root, BorrowKind::Mut);
                        }
                    }
                }
                self.collect_closure_capture_modes(receiver, bound, modes);
                for a in args {
                    self.collect_closure_capture_modes(a, bound, modes);
                }
            }
            ExprKind::CallExpr { callee, args } => {
                self.collect_closure_capture_modes(callee, bound, modes);
                for a in args {
                    self.collect_closure_capture_modes(a, bound, modes);
                }
            }
            ExprKind::EnumVariant { fields, .. } => match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for e in es {
                        self.collect_closure_capture_modes(e, bound, modes);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, v) in fs {
                        self.collect_closure_capture_modes(v, bound, modes);
                    }
                }
            },
            ExprKind::StructLit { fields, .. } => {
                for (_, e) in fields {
                    self.collect_closure_capture_modes(e, bound, modes);
                }
            }
            ExprKind::Index { base, index } => {
                self.collect_closure_capture_modes(base, bound, modes);
                self.collect_closure_capture_modes(index, bound, modes);
            }
            ExprKind::UnsafeBlock(block) | ExprKind::BlockExpr(block) | ExprKind::LoopExpr(block) => {
                let mut inner_bound = bound.clone();
                self.collect_closure_capture_block(block, &mut inner_bound, modes);
            }
            ExprKind::Closure { params, body } => {
                let mut inner_bound = bound.clone();
                for (p, _) in params {
                    inner_bound.insert(p.clone());
                }
                self.collect_closure_capture_modes(body, &mut inner_bound, modes);
            }
            ExprKind::Match { scrutinee, arms } => {
                self.collect_closure_capture_modes(scrutinee, bound, modes);
                for arm in arms {
                    let mut arm_bound = bound.clone();
                    collect_pattern_bound_names(&arm.pat, &mut arm_bound);
                    if let Some(g) = &arm.guard {
                        self.collect_closure_capture_modes(g, &mut arm_bound, modes);
                    }
                    self.collect_closure_capture_modes(&arm.body, &mut arm_bound, modes);
                }
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                self.collect_closure_capture_modes(cond, bound, modes);
                let mut then_bound = bound.clone();
                self.collect_closure_capture_block(then_block, &mut then_bound, modes);
                if let Some(eb) = else_branch {
                    let mut else_bound = bound.clone();
                    self.collect_closure_capture_modes(eb, &mut else_bound, modes);
                }
            }
            ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            } => {
                let mut try_bound = bound.clone();
                self.collect_closure_capture_block(try_block, &mut try_bound, modes);
                let mut catch_bound = bound.clone();
                collect_pattern_bound_names(catch_pat, &mut catch_bound);
                self.collect_closure_capture_block(catch_block, &mut catch_bound, modes);
            }
            ExprKind::Provide { bindings, body } => {
                for (_, be) in bindings {
                    self.collect_closure_capture_modes(be, bound, modes);
                }
                let mut body_bound = bound.clone();
                self.collect_closure_capture_block(body, &mut body_bound, modes);
            }
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::CharLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::PathExpr(_)
            | ExprKind::UnitLit
            | ExprKind::Error => {}
        }
    }

    fn collect_closure_capture_block(
        &self,
        block: &Block,
        bound: &mut HashSet<String>,
        modes: &mut BTreeMap<String, BorrowKind>,
    ) {
        for stmt in &block.stmts {
            self.collect_closure_capture_stmt(stmt, bound, modes);
        }
        if let Some(tail) = &block.tail_expr {
            self.collect_closure_capture_modes(tail, bound, modes);
        }
    }

    fn collect_closure_capture_stmt(
        &self,
        stmt: &Stmt,
        bound: &mut HashSet<String>,
        modes: &mut BTreeMap<String, BorrowKind>,
    ) {
        match &stmt.kind {
            StmtKind::Let { name, init, .. } => {
                self.collect_closure_capture_modes(init, bound, modes);
                bound.insert(name.clone());
            }
            StmtKind::LetPat { pat, init, .. } => {
                self.collect_closure_capture_modes(init, bound, modes);
                collect_pattern_bound_names(pat, bound);
            }
            StmtKind::Assign { target, value } => {
                self.collect_closure_capture_modes(value, bound, modes);
                if let Some(root) = root_place_name(target) {
                    if !bound.contains(&root) {
                        modes.insert(root, BorrowKind::Mut);
                    }
                }
                self.collect_closure_capture_modes(target, bound, modes);
            }
            StmtKind::Expr(e) => {
                self.collect_closure_capture_modes(e, bound, modes);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                self.collect_closure_capture_modes(cond, bound, modes);
                let mut then_bound = bound.clone();
                self.collect_closure_capture_block(then_block, &mut then_bound, modes);
                if let Some(eb) = else_block {
                    let mut else_bound = bound.clone();
                    self.collect_closure_capture_block(eb, &mut else_bound, modes);
                }
            }
            StmtKind::While { cond, body } => {
                self.collect_closure_capture_modes(cond, bound, modes);
                let mut body_bound = bound.clone();
                self.collect_closure_capture_block(body, &mut body_bound, modes);
            }
            StmtKind::For { pat, iter, body } => {
                self.collect_closure_capture_modes(iter, bound, modes);
                let mut body_bound = bound.clone();
                collect_pattern_bound_names(pat, &mut body_bound);
                self.collect_closure_capture_block(body, &mut body_bound, modes);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                let mut body_bound = bound.clone();
                self.collect_closure_capture_block(body, &mut body_bound, modes);
            }
            StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
                if let Some(e) = opt {
                    self.collect_closure_capture_modes(e, bound, modes);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }
}

fn loop_states_equal(
    a: &[HashMap<String, VarInfo>],
    b: &[HashMap<String, VarInfo>],
) -> bool {
    if a.len() != b.len() {
        return false;
    }
    for (scope_a, scope_b) in a.iter().zip(b.iter()) {
        if scope_a.len() != scope_b.len() {
            return false;
        }
        for (name, info_a) in scope_a {
            let Some(info_b) = scope_b.get(name) else {
                return false;
            };
            if info_a.state != info_b.state
                || info_a.moved_paths != info_b.moved_paths
                || info_a.origins != info_b.origins
                || info_a.borrows.len() != info_b.borrows.len()
                || info_a.borrows.iter().any(|br| !info_b.borrows.contains(br))
            {
                return false;
            }
        }
    }
    true
}

pub(crate) fn is_const_literal(expr: &Expr) -> bool {
    matches!(
        expr.kind,
        ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::CharLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::UnitLit
    )
}

pub(crate) fn root_place_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(name.clone()),
        ExprKind::FieldAccess { base, .. } => root_place_name(base),
        ExprKind::TupleIndex { base, .. } => root_place_name(base),
        ExprKind::Index { base, .. } => root_place_name(base),
        ExprKind::Deref(inner) => root_place_name(inner),
        _ => None,
    }
}

pub(crate) fn iter_elem_type(iter_ty: &Type) -> Type {
    match iter_ty {
        Type::Array { elem, .. } | Type::Slice(elem) => (**elem).clone(),
        Type::Ref { inner, .. } => iter_elem_type(inner),
        Type::Generic { name, args } => match name.as_str() {
            "Range" => args.first().cloned().unwrap_or(Type::I64),
            "Iter" => Type::Ref {
                mutable: false,
                inner: Box::new(args.first().cloned().unwrap_or(Type::Unit)),
            },
            "IterMut" => Type::Ref {
                mutable: true,
                inner: Box::new(args.first().cloned().unwrap_or(Type::Unit)),
            },
            "IntoIter" | "Vec" | "Set" => args.first().cloned().unwrap_or(Type::Unit),
            "Map" => {
                let k = args.first().cloned().unwrap_or(Type::Unit);
                let v = args.get(1).cloned().unwrap_or(Type::Unit);
                Type::Tuple(vec![k, v])
            }
            _ => args.first().cloned().unwrap_or(Type::Unit),
        },
        _ => Type::Unit,
    }
}

fn merge_var_state(a: &VarState, b: &VarState) -> VarState {
    match (a, b) {
        (VarState::Initialized, VarState::Initialized) => VarState::Initialized,
        (VarState::Moved(s), VarState::Moved(_)) => VarState::Moved(*s),
        (VarState::Moved(s), _) | (_, VarState::Moved(s)) => VarState::MaybeMoved(*s),
        (VarState::MaybeMoved(s), _) | (_, VarState::MaybeMoved(s)) => VarState::MaybeMoved(*s),
    }
}

pub(crate) fn merge_branch_states(
    mut a: Vec<HashMap<String, VarInfo>>,
    b: Vec<HashMap<String, VarInfo>>,
) -> Vec<HashMap<String, VarInfo>> {
    for (scope_a, scope_b) in a.iter_mut().zip(b.iter()) {
        for (name, info_a) in scope_a.iter_mut() {
            if let Some(info_b) = scope_b.get(name) {
                let orig_a_state = info_a.state.clone();
                info_a.state = merge_var_state(&orig_a_state, &info_b.state);
                if matches!(info_a.state, VarState::Moved(_)) {
                    info_a.moved_paths.clear();
                } else {
                    let mut all_paths: BTreeSet<Vec<PlaceProj>> =
                        info_a.moved_paths.keys().cloned().collect();
                    all_paths.extend(info_b.moved_paths.keys().cloned());
                    let mut merged_paths = BTreeMap::new();
                    for p in all_paths {
                        let sa = info_a.moved_paths.get(&p).unwrap_or(&orig_a_state);
                        let sb = info_b.moved_paths.get(&p).unwrap_or(&info_b.state);
                        let ms = merge_var_state(sa, sb);
                        if ms != VarState::Initialized {
                            merged_paths.insert(p, ms);
                        }
                    }
                    info_a.moved_paths = merged_paths;
                }
                // Union inferred origins across control-flow branches
                info_a.origins.extend(info_b.origins.iter().cloned());
                // Union active borrows across control-flow branches
                for borrow in &info_b.borrows {
                    if !info_a.borrows.contains(borrow) {
                        info_a.borrows.push(borrow.clone());
                    }
                }
            }
        }
    }
    a
}

pub(crate) fn compute_last_uses(block: &Block) -> HashMap<String, usize> {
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
        StmtKind::Let { init, .. } | StmtKind::LetPat { init, .. } => collect_expr_uses(init, out),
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
        StmtKind::For { iter, body, .. } => {
            collect_expr_uses(iter, out);
            collect_block_uses(body, out);
        }
        StmtKind::Loop { body } | StmtKind::Scope { body } => {
            collect_block_uses(body, out);
        }
        StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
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

pub(crate) fn collect_expr_uses(expr: &Expr, out: &mut HashSet<String>) {
    match &expr.kind {
        ExprKind::Ident(n) => {
            out.insert(n.clone());
        }
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Move(e)
        | ExprKind::MutArg(e)
        | ExprKind::Deref(e)
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::Await(e)
        | ExprKind::TryOp(e)
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::TupleIndex { base: e, .. }
        | ExprKind::ArrayRepeat { value: e, .. } => collect_expr_uses(e, out),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => {
            collect_expr_uses(lhs, out);
            collect_expr_uses(rhs, out);
        }
        ExprKind::Call { callee, args, .. } => {
            out.insert(callee.clone());
            for a in args {
                collect_expr_uses(a, out);
            }
        }
        ExprKind::PathCall { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. }
        | ExprKind::ArrayLit(args)
        | ExprKind::Tuple(args)
        | ExprKind::StringInterp { exprs: args, .. } => {
            for a in args {
                collect_expr_uses(a, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_expr_uses(receiver, out);
            for a in args {
                collect_expr_uses(a, out);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_expr_uses(callee, out);
            for a in args {
                collect_expr_uses(a, out);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => {}
            EnumVariantInit::Tuple(es) => {
                for e in es {
                    collect_expr_uses(e, out);
                }
            }
            EnumVariantInit::Struct(fs) => {
                for (_, v) in fs {
                    collect_expr_uses(v, out);
                }
            }
        },
        ExprKind::StructLit { fields, .. } => {
            for (_, e) in fields {
                collect_expr_uses(e, out);
            }
        }
        ExprKind::Index { base, index } => {
            collect_expr_uses(base, out);
            collect_expr_uses(index, out);
        }
        ExprKind::UnsafeBlock(block) | ExprKind::BlockExpr(block) | ExprKind::LoopExpr(block) => {
            collect_block_uses(block, out);
        }
        ExprKind::Closure { body, .. } => collect_expr_uses(body, out),
        ExprKind::Match { scrutinee, arms } => {
            collect_expr_uses(scrutinee, out);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_expr_uses(g, out);
                }
                collect_expr_uses(&arm.body, out);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_expr_uses(cond, out);
            collect_block_uses(then_block, out);
            if let Some(eb) = else_branch {
                collect_expr_uses(eb, out);
            }
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_block_uses(try_block, out);
            collect_block_uses(catch_block, out);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, be) in bindings {
                collect_expr_uses(be, out);
            }
            collect_block_uses(body, out);
        }
        _ => {}
    }
}

pub(crate) fn expr_diverges(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => block_diverges(b),
        ExprKind::IfExpr {
            then_block,
            else_branch: Some(eb),
            ..
        } => block_diverges(then_block) && expr_diverges(eb),
        _ => false,
    }
}

pub(crate) fn block_diverges(block: &Block) -> bool {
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
            StmtKind::Scope { body }
                if block_diverges(body) => {
                    return true;
                }
            _ => {}
        }
    }
    false
}
