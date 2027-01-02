use std::collections::BTreeSet;

use ichor_ast::{Expr, ExprKind};
use ichor_span::{Diagnostic, Span};
use ichor_typeck::Type;

use crate::cfg::{is_const_literal, root_place_name};
use crate::types::{ActiveBorrow, BorrowChecker, BorrowKind, Origin};

impl<'a> BorrowChecker<'a> {
    /// Computes the origin set for borrowing a place rooted at `name`.
    pub(crate) fn origins_for_place_borrow(&self, name: &str) -> BTreeSet<Origin> {
        let mut out = BTreeSet::new();
        if let Some((_, info)) = self.find_var(name) {
            if matches!(info.ty, Type::Ref { .. }) && !info.origins.is_empty() {
                // Reborrow inherits the transitive root origins of the view.
                out.extend(info.origins.iter().cloned());
            } else if !info.is_local {
                out.insert(Origin::Param {
                    name: name.to_string(),
                    is_arena: info.is_arena,
                });
            } else if info.is_arena {
                out.insert(Origin::Arena {
                    name: name.to_string(),
                    scope_depth: info.scope_depth,
                    decl_span: info.decl_span,
                });
            } else {
                out.insert(Origin::Local {
                    name: name.to_string(),
                    scope_depth: info.scope_depth,
                    decl_span: info.decl_span,
                });
            }
        } else if self.typed.statics.contains_key(name) {
            out.insert(Origin::Static {
                name: name.to_string(),
            });
        }
        out
    }

    pub(crate) fn check_scope_escape(
        &mut self,
        target_name: &str,
        target_depth: usize,
        origins: &BTreeSet<Origin>,
        value_span: Span,
    ) {
        for origin in origins {
            if origin.scope_depth() > target_depth {
                if origin.is_arena() {
                    let mut diag = Diagnostic::error(
                        "E0311",
                        format!(
                            "arena view derived from `{}` cannot escape its arena scope into `{}`",
                            origin.name(),
                            target_name
                        ),
                        value_span,
                    );
                    if let Some(dspan) = origin.decl_span() {
                        diag = diag.with_note(
                            format!(
                                "arena `{}` is owned in an inner scope declared here; keep views within the arena's scope or copy out an owned value",
                                origin.name()
                            ),
                            Some(dspan),
                        );
                    }
                    self.errors.push(diag);
                } else {
                    let mut diag = Diagnostic::error(
                        "E0310",
                        format!(
                            "borrowed value `{}` does not live long enough; escapes lexical scope into `{}`",
                            origin.name(),
                            target_name
                        ),
                        value_span,
                    );
                    if let Some(dspan) = origin.decl_span() {
                        diag = diag.with_note(
                            format!(
                                "local variable `{}` declared here is dropped at the end of its block; bind it in an outer scope or copy the value",
                                origin.name()
                            ),
                            Some(dspan),
                        );
                    }
                    self.errors.push(diag);
                }
            }
        }
    }

    pub(crate) fn check_escaping_return(&mut self, expr: &Expr, origins: &BTreeSet<Origin>) {
        let ty = self.expr_types
            .get(&expr.key())
            .cloned()
            .unwrap_or(Type::Unit);
        if !self.type_contains_ref(&ty) && origins.is_empty() {
            return;
        }
        for origin in origins {
            match origin {
                Origin::Arena {
                    name, decl_span, ..
                } => {
                    self.errors.push(
                        Diagnostic::error(
                            "E0311",
                            format!(
                                "cannot return view derived from local arena `{}`",
                                name
                            ),
                            expr.span,
                        )
                        .with_note(
                            format!(
                                "arena `{}` is declared here and freed on return; pass the arena as a parameter or return an owned value",
                                name
                            ),
                            Some(*decl_span),
                        ),
                    );
                }
                Origin::Local {
                    name, decl_span, ..
                } => {
                    self.errors.push(
                        Diagnostic::error(
                            "E0309",
                            format!(
                                "cannot return reference to local variable `{}`",
                                name
                            ),
                            expr.span,
                        )
                        .with_note(
                            format!(
                                "local variable `{}` is declared here and dropped on return; return an owned value instead",
                                name
                            ),
                            Some(*decl_span),
                        ),
                    );
                }
                Origin::Static { .. } | Origin::Param { .. } => {}
            }
        }
    }

    pub(crate) fn temporary_origin(&self, span: Span) -> BTreeSet<Origin> {
        let mut out = BTreeSet::new();
        out.insert(Origin::Local {
            name: "<temporary>".to_string(),
            scope_depth: self.scopes.len().saturating_sub(1),
            decl_span: span,
        });
        out
    }

    pub(crate) fn register_shared_borrows_for_origins(
        &mut self,
        origins: &BTreeSet<Origin>,
        holder_name: &str,
        span: Span,
    ) {
        for origin in origins {
            if matches!(origin, Origin::Static { .. }) {
                continue;
            }
            if let Some(info) = self.find_var_mut(origin.name()) {
                if !info.borrows.iter().any(|b| b.kind == BorrowKind::Mut)
                    && !info.borrows.iter().any(|b| {
                        b.kind == BorrowKind::Shared
                            && b.holder.as_deref() == Some(holder_name)
                    })
                {
                    info.borrows.push(ActiveBorrow {
                        kind: BorrowKind::Shared,
                        path: Vec::new(),
                        holder: Some(holder_name.to_string()),
                        span,
                    });
                }
            }
        }
    }

    /// Read-only origin lookup for LHS place expressions used by `resolve_indirect_assign_target`.
    pub(crate) fn place_origins(&self, expr: &Expr) -> BTreeSet<Origin> {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if let Some((_, info)) = self.find_var(name) {
                    info.origins.clone()
                } else if self.typed.statics.contains_key(name) {
                    let mut out = BTreeSet::new();
                    out.insert(Origin::Static { name: name.clone() });
                    out
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::Borrow {
                mutable,
                expr: inner,
            } => {
                if let Some(name) = root_place_name(inner) {
                    self.origins_for_place_borrow(&name)
                } else if !*mutable && is_const_literal(inner) {
                    BTreeSet::new()
                } else {
                    self.temporary_origin(expr.span)
                }
            }
            ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::Deref(base)
            | ExprKind::Cast { expr: base, .. }
            | ExprKind::Move(base) => self.place_origins(base),
            _ => BTreeSet::new(),
        }
    }
}
