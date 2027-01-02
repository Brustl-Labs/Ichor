use std::collections::{BTreeMap, BTreeSet, HashMap};

use ichor_ast::{LocalExprId, ModuleId, ParamMode};
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{ReceiverMode, Type, TypedProgram};

/// Deterministic origin of a borrowed `view T` or `mut view T`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Origin {
    /// Originates from a global `static` / `static mut` item (lives for `'static`).
    Static { name: String },
    /// Originates from a function parameter (scope depth 0, safe to return).
    Param { name: String, is_arena: bool },
    /// Originates from a local binding declared at `scope_depth`.
    Local {
        name: String,
        scope_depth: usize,
        decl_span: Span,
    },
    /// Originates from a local arena binding declared at `scope_depth`.
    Arena {
        name: String,
        scope_depth: usize,
        decl_span: Span,
    },
}

impl Origin {
    pub(crate) fn name(&self) -> &str {
        match self {
            Origin::Static { name }
            | Origin::Param { name, .. }
            | Origin::Local { name, .. }
            | Origin::Arena { name, .. } => name,
        }
    }

    pub(crate) fn scope_depth(&self) -> usize {
        match self {
            Origin::Static { .. } | Origin::Param { .. } => 0,
            Origin::Local { scope_depth, .. } | Origin::Arena { scope_depth, .. } => *scope_depth,
        }
    }

    pub(crate) fn is_arena(&self) -> bool {
        match self {
            Origin::Static { .. } | Origin::Local { .. } => false,
            Origin::Param { is_arena, .. } => *is_arena,
            Origin::Arena { .. } => true,
        }
    }

    pub(crate) fn decl_span(&self) -> Option<Span> {
        match self {
            Origin::Static { .. } | Origin::Param { .. } => None,
            Origin::Local { decl_span, .. } | Origin::Arena { decl_span, .. } => Some(*decl_span),
        }
    }
}

pub(crate) fn is_arena_type(ty: &Type) -> bool {
    match ty {
        Type::Struct(name) => name == "Arena" || name.ends_with("Arena"),
        Type::Ref { inner, .. } | Type::Box(inner) => is_arena_type(inner),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VarState {
    Initialized,
    Moved(Span),
    MaybeMoved(Span),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum PlaceProj {
    Field(String),
    TupleIndex(usize),
    Deref,
}

#[derive(Debug, Clone)]
pub(crate) enum PlaceOrigin {
    Owned {
        root: String,
        path: Vec<PlaceProj>,
    },
    ThroughRef,
    ThroughIndex {
        through_ref: bool,
    },
    Other,
}

pub(crate) fn paths_overlap(a: &[PlaceProj], b: &[PlaceProj]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

pub(crate) fn format_place_path(root: &str, path: &[PlaceProj]) -> String {
    let mut out = root.to_string();
    for proj in path {
        match proj {
            PlaceProj::Field(f) => {
                out.push('.');
                out.push_str(f);
            }
            PlaceProj::TupleIndex(i) => {
                out.push('.');
                out.push_str(&i.to_string());
            }
            PlaceProj::Deref => {
                out = format!("*{}", out);
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BorrowKind {
    Shared,
    Mut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActiveBorrow {
    pub(crate) kind: BorrowKind,
    pub(crate) path: Vec<PlaceProj>,
    pub(crate) holder: Option<String>,
    pub(crate) span: Span,
}

#[derive(Debug, Clone)]
pub(crate) struct VarInfo {
    pub(crate) mutable: bool,
    pub(crate) ty: Type,
    pub(crate) state: VarState,
    /// Per-projection move state for owned struct fields and `Box<T>` dereferences.
    /// Only non-`Initialized` sub-places are recorded.
    pub(crate) moved_paths: BTreeMap<Vec<PlaceProj>, VarState>,
    pub(crate) borrows: Vec<ActiveBorrow>,
    /// Inferred set of origins for view bindings (`view T` / `mut view T`).
    pub(crate) origins: BTreeSet<Origin>,
    /// Lexical scope depth (0 = function params, 1 = function body, 2+ = nested blocks).
    pub(crate) scope_depth: usize,
    /// True if declared as a local variable (not a function parameter).
    pub(crate) is_local: bool,
    /// True if this binding owns or references an arena.
    pub(crate) is_arena: bool,
    /// Declaration span for clear origin diagnostics.
    pub(crate) decl_span: Span,
}

#[derive(Debug, Clone)]
pub(crate) struct LoopValueFrame {
    pub(crate) holder: String,
    pub(crate) entry_depth: usize,
    pub(crate) origins: BTreeSet<Origin>,
    pub(crate) borrows: Vec<(String, ActiveBorrow)>,
}

pub(crate) struct BorrowChecker<'a> {
    pub(crate) typed: &'a TypedProgram,
    pub(crate) expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
    pub(crate) method_receiver_modes: &'a HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    pub(crate) param_modes: Option<&'a HashMap<String, Vec<ParamMode>>>,
    pub(crate) scopes: Vec<HashMap<String, VarInfo>>,
    pub(crate) concurrency_scopes: Vec<(String, usize)>,
    pub(crate) loop_value_stack: Vec<Option<LoopValueFrame>>,
    pub(crate) provide_depth: usize,
    pub(crate) errors: Vec<Diagnostic>,
}

impl<'a> BorrowChecker<'a> {
    pub(crate) fn new(typed: &'a TypedProgram) -> Self {
        Self::with_modes(typed, &typed.expr_types, None)
    }

    pub(crate) fn with_modes(
        typed: &'a TypedProgram,
        expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
        param_modes: Option<&'a HashMap<String, Vec<ParamMode>>>,
    ) -> Self {
        Self::with_modes_and_receivers(
            typed,
            expr_types,
            &typed.method_receiver_modes,
            param_modes,
        )
    }

    pub(crate) fn with_modes_and_receivers(
        typed: &'a TypedProgram,
        expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
        method_receiver_modes: &'a HashMap<(ModuleId, LocalExprId), ReceiverMode>,
        param_modes: Option<&'a HashMap<String, Vec<ParamMode>>>,
    ) -> Self {
        Self {
            typed,
            expr_types,
            method_receiver_modes,
            param_modes,
            scopes: vec![HashMap::new()],
            concurrency_scopes: Vec::new(),
            loop_value_stack: Vec::new(),
            provide_depth: 0,
            errors: Vec::new(),
        }
    }

    pub(crate) fn find_var(&self, name: &str) -> Option<(usize, &VarInfo)> {
        for (idx, scope) in self.scopes.iter().enumerate().rev() {
            if let Some(info) = scope.get(name) {
                return Some((idx, info));
            }
        }
        None
    }

    pub(crate) fn find_var_mut(&mut self, name: &str) -> Option<&mut VarInfo> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(info) = scope.get_mut(name) {
                return Some(info);
            }
        }
        None
    }

    pub(crate) fn release_borrows_held_by(&mut self, holder_name: &str) {
        for scope in &mut self.scopes {
            for info in scope.values_mut() {
                info.borrows
                    .retain(|b| b.holder.as_deref() != Some(holder_name));
            }
        }
    }

    pub(crate) fn transfer_borrows_holder(&mut self, from_holder: &str, to_holder: &str) {
        for scope in &mut self.scopes {
            for info in scope.values_mut() {
                for b in &mut info.borrows {
                    if b.holder.as_deref() == Some(from_holder) {
                        b.holder = Some(to_holder.to_string());
                    }
                }
            }
        }
    }

    pub(crate) fn clone_borrows_holder(&mut self, from_holder: &str, to_holder: &str) {
        for scope in &mut self.scopes {
            for info in scope.values_mut() {
                let cloned: Vec<ActiveBorrow> = info
                    .borrows
                    .iter()
                    .filter(|b| b.holder.as_deref() == Some(from_holder))
                    .map(|b| ActiveBorrow {
                        kind: b.kind,
                        path: b.path.clone(),
                        holder: Some(to_holder.to_string()),
                        span: b.span,
                    })
                    .collect();
                for c in cloned {
                    if !info.borrows.contains(&c) {
                        info.borrows.push(c);
                    }
                }
            }
        }
    }

    pub(crate) fn has_borrows_held_by(&self, holder_name: &str) -> bool {
        for scope in &self.scopes {
            for info in scope.values() {
                if info
                    .borrows
                    .iter()
                    .any(|b| b.holder.as_deref() == Some(holder_name))
                {
                    return true;
                }
            }
        }
        false
    }
}
