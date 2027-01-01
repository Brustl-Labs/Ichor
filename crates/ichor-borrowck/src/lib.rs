use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ichor_ast::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{receiver_has_immutable_ref, ReceiverMode, Type, TypedProgram};

/// Verifies lifetime-free ownership, move semantics, mutability, aliasing XOR mutability,
/// deterministic local origin inference, and lexical/arena scope-escape safety for all
/// functions in the program.
///
/// Complexity: O(N) linear per function body (at most 2 passes per `while` loop),
/// with parallel per-function checking via `std::thread::scope` and zero whole-program
/// pointer analysis.
pub fn check_borrows(program: &Program, typed: &TypedProgram) -> Result<(), Vec<Diagnostic>> {
    check_borrows_impl(program, typed, None)
}

/// Verifies ownership and borrows for a single function body against a pre-resolved `TypedProgram`.
pub fn check_single_fn_borrows(fn_def: &FnDef, typed: &TypedProgram) -> Vec<Diagnostic> {
    let mut checker = BorrowChecker::new(typed);
    checker.check_fn(fn_def);
    checker.errors
}

/// Zero-copy single-function borrow checker using an external per-function `expr_types` map
/// and resolved cross-module parameter ownership modes.
pub fn check_single_fn_borrows_with_expr_types(
    fn_def: &FnDef,
    typed: &TypedProgram,
    expr_types: &HashMap<(ModuleId, LocalExprId), Type>,
    param_modes: Option<&HashMap<String, Vec<ParamMode>>>,
) -> Vec<Diagnostic> {
    check_single_fn_borrows_with_expr_types_and_receivers(
        fn_def,
        typed,
        expr_types,
        &typed.method_receiver_modes,
        param_modes,
    )
}

/// Zero-copy single-function borrow checker using external per-function `expr_types`
/// and `method_receiver_modes` maps alongside resolved cross-module parameter ownership modes.
pub fn check_single_fn_borrows_with_expr_types_and_receivers(
    fn_def: &FnDef,
    typed: &TypedProgram,
    expr_types: &HashMap<(ModuleId, LocalExprId), Type>,
    method_receiver_modes: &HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    param_modes: Option<&HashMap<String, Vec<ParamMode>>>,
) -> Vec<Diagnostic> {
    let mut checker = BorrowChecker::with_modes_and_receivers(
        typed,
        expr_types,
        method_receiver_modes,
        param_modes,
    );
    checker.check_fn(fn_def);
    checker.errors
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

fn collect_fns_and_modes<'a>(
    items: &'a [Item],
    item_mask: Option<&[bool]>,
    root_idx: Option<usize>,
    fns: &mut Vec<&'a FnDef>,
    param_modes: &mut HashMap<String, Vec<ParamMode>>,
) {
    for (idx, it) in items.iter().enumerate() {
        let report_idx = root_idx.unwrap_or(idx);
        let included = item_mask
            .and_then(|m| m.get(report_idx).copied())
            .unwrap_or(true);
        match it {
            Item::Function(f) => {
                let modes: Vec<ParamMode> = f.params.iter().map(|p| p.mode).collect();
                param_modes.insert(f.name.clone(), modes);
                if included {
                    fns.push(f);
                }
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    if included {
                        fns.push(m);
                    }
                }
            }
            Item::Mod(m) => {
                if let Some(sub) = &m.items {
                    collect_fns_and_modes(sub, item_mask, Some(report_idx), fns, param_modes);
                }
            }
            _ => {}
        }
    }
}

fn check_borrows_impl(
    program: &Program,
    typed: &TypedProgram,
    item_mask: Option<&[bool]>,
) -> Result<(), Vec<Diagnostic>> {
    let program = typed.lowered_program.as_ref().unwrap_or(program);
    let mut fns: Vec<&FnDef> = Vec::new();
    let mut param_modes: HashMap<String, Vec<ParamMode>> = HashMap::new();
    collect_fns_and_modes(&program.items, item_mask, None, &mut fns, &mut param_modes);

    let mut errors = Vec::new();
    if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = fns.len().div_ceil(num_threads);
        let pm_ref = &param_modes;
        let results: Vec<Vec<Diagnostic>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut local_errs = Vec::new();
                    for f in chunk {
                        let mut checker =
                            BorrowChecker::with_modes(typed, &typed.expr_types, Some(pm_ref));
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
            let mut checker =
                BorrowChecker::with_modes(typed, &typed.expr_types, Some(&param_modes));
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

/// Deterministic origin of a borrowed `view T` or `mut view T`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Origin {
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
    fn name(&self) -> &str {
        match self {
            Origin::Param { name, .. }
            | Origin::Local { name, .. }
            | Origin::Arena { name, .. } => name,
        }
    }

    fn scope_depth(&self) -> usize {
        match self {
            Origin::Param { .. } => 0,
            Origin::Local { scope_depth, .. } | Origin::Arena { scope_depth, .. } => *scope_depth,
        }
    }

    fn is_arena(&self) -> bool {
        match self {
            Origin::Param { is_arena, .. } => *is_arena,
            Origin::Arena { .. } => true,
            Origin::Local { .. } => false,
        }
    }

    fn decl_span(&self) -> Option<Span> {
        match self {
            Origin::Param { .. } => None,
            Origin::Local { decl_span, .. } | Origin::Arena { decl_span, .. } => Some(*decl_span),
        }
    }
}

fn is_arena_type(ty: &Type) -> bool {
    match ty {
        Type::Struct(name) => name == "Arena" || name.ends_with("Arena"),
        Type::Ref { inner, .. } | Type::Box(inner) => is_arena_type(inner),
        _ => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum VarState {
    Initialized,
    Moved(Span),
    MaybeMoved(Span),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum PlaceProj {
    Field(String),
    TupleIndex(usize),
    Deref,
}

#[derive(Debug, Clone)]
enum PlaceOrigin {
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

fn paths_overlap(a: &[PlaceProj], b: &[PlaceProj]) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn format_place_path(root: &str, path: &[PlaceProj]) -> String {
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
enum BorrowKind {
    Shared,
    Mut,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveBorrow {
    kind: BorrowKind,
    path: Vec<PlaceProj>,
    holder: Option<String>,
    span: Span,
}

#[derive(Debug, Clone)]
struct VarInfo {
    mutable: bool,
    ty: Type,
    state: VarState,
    /// Per-projection move state for owned struct fields and `Box<T>` dereferences.
    /// Only non-`Initialized` sub-places are recorded.
    moved_paths: BTreeMap<Vec<PlaceProj>, VarState>,
    borrows: Vec<ActiveBorrow>,
    /// Inferred set of origins for view bindings (`view T` / `mut view T`).
    origins: BTreeSet<Origin>,
    /// Lexical scope depth (0 = function params, 1 = function body, 2+ = nested blocks).
    scope_depth: usize,
    /// True if declared as a local variable (not a function parameter).
    is_local: bool,
    /// True if this binding owns or references an arena.
    is_arena: bool,
    /// Declaration span for clear origin diagnostics.
    decl_span: Span,
}

#[derive(Debug, Clone)]
struct LoopValueFrame {
    holder: String,
    entry_depth: usize,
    origins: BTreeSet<Origin>,
    borrows: Vec<(String, ActiveBorrow)>,
}

struct BorrowChecker<'a> {
    typed: &'a TypedProgram,
    expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
    method_receiver_modes: &'a HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    param_modes: Option<&'a HashMap<String, Vec<ParamMode>>>,
    scopes: Vec<HashMap<String, VarInfo>>,
    concurrency_scopes: Vec<(String, usize)>,
    loop_value_stack: Vec<Option<LoopValueFrame>>,
    provide_depth: usize,
    errors: Vec<Diagnostic>,
}

impl<'a> BorrowChecker<'a> {
    fn new(typed: &'a TypedProgram) -> Self {
        Self::with_modes(typed, &typed.expr_types, None)
    }

    fn with_modes(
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

    fn with_modes_and_receivers(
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

    fn type_contains_non_send_guard(&self, ty: &Type) -> Option<String> {
        let mut visited = HashSet::new();
        self.type_contains_non_send_guard_inner(ty, &mut visited)
    }

    fn type_contains_non_send_guard_inner(
        &self,
        ty: &Type,
        visited: &mut HashSet<String>,
    ) -> Option<String> {
        match ty {
            Type::Struct(name) => {
                if matches!(
                    name.as_str(),
                    "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
                ) {
                    return Some(name.clone());
                }
                if !visited.insert(name.clone()) {
                    return None;
                }
                if let Some(sinfo) = self.typed.structs.get(name) {
                    for (_, fty) in &sinfo.fields {
                        if let Some(g) = self.type_contains_non_send_guard_inner(fty, visited) {
                            return Some(g);
                        }
                    }
                }
                None
            }
            Type::Generic { name, args } => {
                if matches!(
                    name.as_str(),
                    "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard"
                ) {
                    return Some(name.clone());
                }
                for arg in args {
                    if let Some(g) = self.type_contains_non_send_guard_inner(arg, visited) {
                        return Some(g);
                    }
                }
                if visited.insert(name.clone()) {
                    if let Some(sinfo) = self.typed.structs.get(name) {
                        for (_, fty) in &sinfo.fields {
                            if let Some(g) = self.type_contains_non_send_guard_inner(fty, visited) {
                                return Some(g);
                            }
                        }
                    }
                }
                None
            }
            Type::Enum(name) => {
                if !visited.insert(format!("enum::{}", name)) {
                    return None;
                }
                if let Some(einfo) = self.typed.enums.get(name) {
                    for variant in &einfo.variants {
                        for (_, fty) in &variant.fields {
                            if let Some(g) = self.type_contains_non_send_guard_inner(fty, visited) {
                                return Some(g);
                            }
                        }
                    }
                }
                None
            }
            Type::Ref { inner, .. }
            | Type::Box(inner)
            | Type::Slice(inner)
            | Type::Array { elem: inner, .. } => {
                self.type_contains_non_send_guard_inner(inner, visited)
            }
            Type::Tuple(elems) => {
                for elem in elems {
                    if let Some(g) = self.type_contains_non_send_guard_inner(elem, visited) {
                        return Some(g);
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn check_await_suspension_safety(&mut self, await_span: Span) {
        let mut guard_errors = Vec::new();
        let mut borrow_errors = Vec::new();
        for scope in &self.scopes {
            for (name, info) in scope {
                if matches!(info.state, VarState::Moved(_)) {
                    continue;
                }
                if let Some(guard_name) = self.type_contains_non_send_guard(&info.ty) {
                    guard_errors.push(
                        Diagnostic::error(
                            "E0601",
                            format!(
                                "`{}` of type `{}` (containing `!Send` lock guard `{}`) cannot be held across an `.await` suspension point",
                                name,
                                info.ty,
                                guard_name
                            ),
                            await_span,
                        )
                        .with_note(
                            "lock guard bound here; unlock or drop it before awaiting",
                            Some(info.decl_span),
                        ),
                    );
                    continue;
                }
                if self.type_contains_ref(&info.ty) {
                    for origin in &info.origins {
                        if let Origin::Local {
                            name: orig_name,
                            ..
                        } = origin
                        {
                            borrow_errors.push(
                                Diagnostic::error(
                                    "E0604",
                                    format!(
                                        "borrow `{}` of local variable `{}` cannot be held across an `.await` suspension point",
                                        name, orig_name
                                    ),
                                    await_span,
                                )
                                .with_note(
                                    "local borrow bound here; do not hold stack references across await",
                                    Some(info.decl_span),
                                ),
                            );
                            break;
                        }
                    }
                }
            }
        }
        self.errors.extend(guard_errors);
        self.errors.extend(borrow_errors);
    }

    fn type_contains_ref(&self, ty: &Type) -> bool {
        let mut visited = HashSet::new();
        self.type_contains_ref_inner(ty, &mut visited)
    }

    fn type_contains_ref_inner(&self, ty: &Type, visited: &mut HashSet<String>) -> bool {
        match ty {
            Type::Ref { .. } => true,
            Type::Box(inner) | Type::Slice(inner) => self.type_contains_ref_inner(inner, visited),
            Type::Array { elem, .. } => self.type_contains_ref_inner(elem, visited),
            Type::Tuple(elems) => elems
                .iter()
                .any(|e| self.type_contains_ref_inner(e, visited)),
            Type::Generic { name, args } => {
                matches!(name.as_str(), "Iter" | "IterMut")
                    || args
                        .iter()
                        .any(|a| self.type_contains_ref_inner(a, visited))
            }
            Type::Struct(name) => {
                if !visited.insert(name.clone()) {
                    return false;
                }
                if let Some(sinfo) = self.typed.structs.get(name) {
                    for (_, fty) in &sinfo.fields {
                        if self.type_contains_ref_inner(fty, visited) {
                            return true;
                        }
                    }
                }
                false
            }
            Type::Enum(name) => {
                if !visited.insert(format!("enum::{}", name)) {
                    return false;
                }
                if let Some(einfo) = self.typed.enums.get(name) {
                    for v in &einfo.variants {
                        for fty in &v.tuple_fields {
                            if self.type_contains_ref_inner(fty, visited) {
                                return true;
                            }
                        }
                        for (_, fty) in &v.struct_fields {
                            if self.type_contains_ref_inner(fty, visited) {
                                return true;
                            }
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }

    fn check_fn(&mut self, f: &FnDef) {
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

    fn bind_pattern_vars(
        &mut self,
        pat: &Pattern,
        ty: &Type,
        decl_span: Span,
        init_origins: &BTreeSet<Origin>,
        ref_binders: &mut Vec<(String, bool)>,
    ) {
        let scope_depth = self.scopes.len().saturating_sub(1);
        let peeled = match ty {
            Type::Ref { inner, .. } => inner.as_ref(),
            other => other,
        };
        match &pat.kind {
            PatternKind::Binding { name, mutable } => {
                let is_unit_variant = match peeled {
                    Type::Enum(en_name) => self.typed.enums.get(en_name).is_some_and(|en| {
                        en.variants
                            .iter()
                            .any(|v| !v.is_tuple && !v.is_struct && v.name == *name)
                    }),
                    Type::Generic { name: gname, .. } if gname == "Option" => name == "None",
                    _ => false,
                };
                if is_unit_variant {
                    return;
                }
                let resolved_ty = self
                    .typed
                    .pattern_binding_types
                    .get(&(pat.span, name.clone()))
                    .cloned()
                    .unwrap_or_else(|| ty.clone());
                let holds_ref = self.type_contains_ref(&resolved_ty);
                let origins = if holds_ref {
                    ref_binders.push((name.clone(), !resolved_ty.is_copy()));
                    init_origins.clone()
                } else {
                    BTreeSet::new()
                };
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(
                        name.clone(),
                        VarInfo {
                            mutable: *mutable,
                            is_arena: is_arena_type(&resolved_ty),
                            ty: resolved_ty,
                            state: VarState::Initialized,
                            moved_paths: BTreeMap::new(),
                            borrows: Vec::new(),
                            origins,
                            scope_depth,
                            is_local: true,
                            decl_span,
                        },
                    );
                }
            }
            PatternKind::Tuple(ps) => {
                let elem_tys: Vec<Type> = match peeled {
                    Type::Tuple(ts) => ts.clone(),
                    _ => vec![Type::Unit; ps.len()],
                };
                for (i, p) in ps.iter().enumerate() {
                    let pt = elem_tys.get(i).cloned().unwrap_or(Type::Unit);
                    self.bind_pattern_vars(p, &pt, decl_span, init_origins, ref_binders);
                }
            }
            PatternKind::Slice(ps) => {
                let elem_ty = match peeled {
                    Type::Array { elem, .. } | Type::Slice(elem) => elem.as_ref().clone(),
                    _ => Type::Unit,
                };
                for p in ps {
                    self.bind_pattern_vars(p, &elem_ty, decl_span, init_origins, ref_binders);
                }
            }
            PatternKind::TupleVariant { path, fields } => {
                let variant_name = path.last().map(|s| s.as_str()).unwrap_or("");
                let mut field_tys: Vec<Type> = Vec::new();
                if let Type::Generic { name, args } = peeled {
                    if ((name == "Option" && variant_name == "Some")
                        || (name == "Result" && variant_name == "Ok"))
                        && !args.is_empty()
                    {
                        field_tys.push(args[0].clone());
                    } else if name == "Result" && variant_name == "Err" && args.len() >= 2 {
                        field_tys.push(args[1].clone());
                    }
                }
                if field_tys.is_empty() {
                    let ty_enum = match peeled {
                        Type::Enum(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
                        _ => None,
                    };
                    let path_enum = if path.len() >= 2 {
                        Some(path[path.len() - 2].as_str())
                    } else {
                        None
                    };
                    if let Some(en) = ty_enum
                        .and_then(|n| self.typed.enums.get(n))
                        .or_else(|| path_enum.and_then(|n| self.typed.enums.get(n)))
                    {
                        if let Some(v) = en.variants.iter().find(|v| v.name == variant_name) {
                            field_tys = v.tuple_fields.clone();
                        }
                    } else if let Some(st) = self.typed.structs.get(variant_name) {
                        field_tys = st.fields.iter().map(|(_, t)| t.clone()).collect();
                    }
                }
                for (i, p) in fields.iter().enumerate() {
                    let ft = field_tys.get(i).cloned().unwrap_or(Type::Unit);
                    self.bind_pattern_vars(p, &ft, decl_span, init_origins, ref_binders);
                }
            }
            PatternKind::StructVariant { path, fields, .. } => {
                let target = path.last().map(|s| s.as_str()).unwrap_or("");
                let mut field_map: HashMap<String, Type> = HashMap::new();
                if let Some(st) = self.typed.structs.get(target) {
                    for (fname, fty) in &st.fields {
                        field_map.insert(fname.clone(), fty.clone());
                    }
                } else {
                    let ty_enum = match peeled {
                        Type::Enum(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
                        _ => None,
                    };
                    let path_enum = if path.len() >= 2 {
                        Some(path[path.len() - 2].as_str())
                    } else {
                        None
                    };
                    if let Some(en) = ty_enum
                        .and_then(|n| self.typed.enums.get(n))
                        .or_else(|| path_enum.and_then(|n| self.typed.enums.get(n)))
                    {
                        if let Some(v) = en.variants.iter().find(|v| v.name == target) {
                            for (fname, fty) in &v.struct_fields {
                                field_map.insert(fname.clone(), fty.clone());
                            }
                        }
                    }
                }
                for (fname, sub) in fields {
                    let fty = field_map.get(fname).cloned().unwrap_or(Type::Unit);
                    if let Some(p) = sub {
                        self.bind_pattern_vars(p, &fty, decl_span, init_origins, ref_binders);
                    } else {
                        let resolved_ty = self
                            .typed
                            .pattern_binding_types
                            .get(&(pat.span, fname.clone()))
                            .cloned()
                            .unwrap_or(fty);
                        let holds_ref = self.type_contains_ref(&resolved_ty);
                        let origins = if holds_ref {
                            ref_binders.push((fname.clone(), !resolved_ty.is_copy()));
                            init_origins.clone()
                        } else {
                            BTreeSet::new()
                        };
                        if let Some(scope) = self.scopes.last_mut() {
                            scope.insert(
                                fname.clone(),
                                VarInfo {
                                    mutable: false,
                                    is_arena: is_arena_type(&resolved_ty),
                                    ty: resolved_ty,
                                    state: VarState::Initialized,
                                    moved_paths: BTreeMap::new(),
                                    borrows: Vec::new(),
                                    origins,
                                    scope_depth,
                                    is_local: true,
                                    decl_span,
                                },
                            );
                        }
                    }
                }
            }
            PatternKind::Or(alts) => {
                if let Some(first) = alts.first() {
                    self.bind_pattern_vars(first, ty, decl_span, init_origins, ref_binders);
                }
            }
            _ => {}
        }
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

    fn transfer_borrows_holder(&mut self, from_holder: &str, to_holder: &str) {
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

    fn clone_borrows_holder(&mut self, from_holder: &str, to_holder: &str) {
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

    /// Computes the origin set for borrowing a place rooted at `name`.
    fn origins_for_place_borrow(&self, name: &str) -> BTreeSet<Origin> {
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
        }
        out
    }

    fn check_block(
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

    fn has_borrows_held_by(&self, holder_name: &str) -> bool {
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

    fn check_stmt(&mut self, stmt: &Stmt) {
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
                        if self.type_contains_ref(&val_ty) || !val_origins.is_empty() {
                            let mut diag = Diagnostic::error(
                                "E0604",
                                format!(
                                    "borrowed reference cannot escape into global static `{}`",
                                    target_name
                                ),
                                value.span,
                            )
                            .with_primary_label("reference escapes into global static here")
                            .with_note(
                                "references borrowed on the stack or inside a `scope` block cannot be stored in global `static` variables",
                                None,
                            );
                            if let Some(origin) = val_origins.iter().next() {
                                if let Some(dspan) = origin.decl_span() {
                                    diag = diag.with_secondary_span(
                                        dspan,
                                        format!("borrowed from `{}` declared here", origin.name()),
                                    );
                                }
                            }
                            self.errors.push(diag);
                        }
                        self.check_assign_target(target, stmt.span);
                        return;
                    }
                }

                // Indirect assignments (`*out = ...`, `s.r = ...`, `arr[i] = ...`):
                // enforce scope escape checks and propagate origins to the destination place.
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
                    if self.type_contains_ref(&target_ty) || self.type_contains_ref(&val_ty) {
                        let (target_label, target_depth, local_targets, holder) =
                            self.resolve_indirect_assign_target(target);
                        let new_origins = self.check_expr_for_binding(value, holder.as_deref());
                        self.check_assign_target(target, stmt.span);
                        self.check_scope_escape(
                            &target_label,
                            target_depth,
                            &new_origins,
                            value.span,
                        );
                        for lname in local_targets {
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

    fn check_scope_escape(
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

    fn check_escaping_return(&mut self, expr: &Expr, origins: &BTreeSet<Origin>) {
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
                Origin::Param { .. } => {}
            }
        }
    }

    fn temporary_origin(&self, span: Span) -> BTreeSet<Origin> {
        let mut out = BTreeSet::new();
        out.insert(Origin::Local {
            name: "<temporary>".to_string(),
            scope_depth: self.scopes.len().saturating_sub(1),
            decl_span: span,
        });
        out
    }

    fn resolve_indirect_assign_target(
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

    fn register_shared_borrows_for_origins(
        &mut self,
        origins: &BTreeSet<Origin>,
        holder_name: &str,
        span: Span,
    ) {
        for origin in origins {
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
    fn place_origins(&self, expr: &Expr) -> BTreeSet<Origin> {
        match &expr.kind {
            ExprKind::Ident(name) => self
                .find_var(name)
                .map(|(_, info)| info.origins.clone())
                .unwrap_or_default(),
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

    fn check_write_borrow_conflict(&mut self, root: &str, target_path: &[PlaceProj], span: Span) {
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

    fn check_expr_for_binding(&mut self, expr: &Expr, holder: Option<&str>) -> BTreeSet<Origin> {
        self.check_expr_with_holder(expr, false, holder)
    }

    fn check_call_with_holder(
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
    fn check_call_args_with_holder(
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

    fn finalize_call_temp_holders(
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

    fn check_method_call_with_holder(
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

    fn check_call_expr_with_holder(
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

    fn classify_place(&self, expr: &Expr) -> PlaceOrigin {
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

    fn owned_place_path(&self, expr: &Expr) -> Vec<PlaceProj> {
        match self.classify_place(expr) {
            PlaceOrigin::Owned { path, .. } => path,
            _ => Vec::new(),
        }
    }

    fn restore_assigned_place(&mut self, root: &str, path: &[PlaceProj], span: Span) {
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

    fn check_owned_place_access(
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

    fn check_mut_borrow_pointee(&self, place: &Expr) -> Result<(), (&'static str, String)> {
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

    fn check_no_immutable_ref_in_chain(&self, expr: &Expr) -> Result<(), (&'static str, String)> {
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

    fn check_mut_receiver_access(&self, receiver: &Expr) -> Result<(), (&'static str, String)> {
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

    fn record_method_receiver_borrow(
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

    fn record_borrow(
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

    /// `in_place_ctx`: true when reading through a deref/field/index without moving the base.
    fn check_expr(&mut self, expr: &Expr, in_place_ctx: bool) -> BTreeSet<Origin> {
        self.check_expr_with_holder(expr, in_place_ctx, None)
    }

    /// Unified exhaustive, holder-aware expression evaluator that checks moves/borrows
    /// and deterministically returns the inferred `Origin` set for every expression form.
    fn check_expr_with_holder(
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

    fn check_loop_fixpoint<F>(&mut self, loop_kind: &str, span: Span, mut step: F)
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

    fn collect_closure_capture_modes(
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

fn is_const_literal(expr: &Expr) -> bool {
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

fn root_place_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Ident(name) => Some(name.clone()),
        ExprKind::FieldAccess { base, .. } => root_place_name(base),
        ExprKind::TupleIndex { base, .. } => root_place_name(base),
        ExprKind::Index { base, .. } => root_place_name(base),
        ExprKind::Deref(inner) => root_place_name(inner),
        _ => None,
    }
}

fn iter_elem_type(iter_ty: &Type) -> Type {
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

fn collect_pattern_bound_names(pat: &Pattern, bound: &mut HashSet<String>) {
    match &pat.kind {
        PatternKind::Binding { name, .. } => {
            bound.insert(name.clone());
        }
        PatternKind::Tuple(ps) | PatternKind::Slice(ps) | PatternKind::Or(ps) => {
            for p in ps {
                collect_pattern_bound_names(p, bound);
            }
        }
        PatternKind::TupleVariant { fields, .. } => {
            for p in fields {
                collect_pattern_bound_names(p, bound);
            }
        }
        PatternKind::StructVariant { fields, .. } => {
            for (fname, sub) in fields {
                if let Some(p) = sub {
                    collect_pattern_bound_names(p, bound);
                } else {
                    bound.insert(fname.clone());
                }
            }
        }
        _ => {}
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

fn merge_branch_states(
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

fn collect_expr_uses(expr: &Expr, out: &mut HashSet<String>) {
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

fn expr_diverges(expr: &Expr) -> bool {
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
            StmtKind::Scope { body }
                if block_diverges(body) => {
                    return true;
                }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use ichor_typeck::{EnumInfo, EnumVariantInfo, FnSig, StructInfo};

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

    fn empty_typed() -> TypedProgram {
        TypedProgram {
            structs: HashMap::new(),
            enums: HashMap::new(),
            functions: HashMap::new(),
            statics: HashMap::new(),
            trait_impls: HashMap::new(),
            effects: HashMap::new(),
            effect_impls: HashMap::new(),
            fn_needs: HashMap::new(),
            fn_fails: HashMap::new(),
            fails_result_enums: HashMap::new(),
            try_catch_err_types: HashMap::new(),
            expr_types: HashMap::new(),
            pattern_binding_types: HashMap::new(),
            method_resolutions: HashMap::new(),
            method_receiver_modes: HashMap::new(),
            warnings: Vec::new(),
            lowered_program: None,
        }
    }

    fn mk_expr(id: u32, kind: ExprKind, span: Span) -> Expr {
        Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(id),
            kind,
            span,
        }
    }

    fn mk_fn(name: &str, params: Vec<Param>, stmts: Vec<Stmt>, tail_expr: Option<Expr>) -> FnDef {
        FnDef {
            name: name.to_string(),
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            generics: Vec::new(),
            where_bounds: Vec::new(),
            params,
            return_type: None,
            fails: Vec::new(),
            needs: Vec::new(),
            attrs: Vec::new(),
            body: Block {
                stmts,
                tail_expr: tail_expr.map(Box::new),
                span: Span::new(0, 100),
            },
            span: Span::new(0, 100),
        }
    }

    fn view_i64() -> Type {
        Type::Ref {
            mutable: false,
            inner: Box::new(Type::I64),
        }
    }

    #[test]
    fn block_expr_and_unsafe_block_propagate_origins_e0309_and_e0310() {
        // Case 1: `let r = { &x }; return r;` -> E0309
        let mut typed = empty_typed();
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), view_i64());

        let fn_block = mk_fn(
            "bad_block",
            vec![],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "x".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(1, ExprKind::IntLit(42), Span::new(1, 3)),
                    },
                    span: Span::new(0, 10),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "r".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            4,
                            ExprKind::BlockExpr(Block {
                                stmts: vec![],
                                tail_expr: Some(Box::new(mk_expr(
                                    3,
                                    ExprKind::Borrow {
                                        mutable: false,
                                        expr: Box::new(mk_expr(
                                            2,
                                            ExprKind::Ident("x".into()),
                                            Span::new(15, 16),
                                        )),
                                    },
                                    Span::new(14, 16),
                                ))),
                                span: Span::new(12, 18),
                            }),
                            Span::new(12, 18),
                        ),
                    },
                    span: Span::new(11, 19),
                },
                Stmt {
                    kind: StmtKind::Return(Some(mk_expr(
                        5,
                        ExprKind::Ident("r".into()),
                        Span::new(20, 21),
                    ))),
                    span: Span::new(20, 22),
                },
            ],
            None,
        );
        let errs = check_single_fn_borrows(&fn_block, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0309"),
            "expected E0309 for BlockExpr return, got: {:?}",
            errs
        );

        // Case 2: UnsafeBlock inner local escape -> E0310
        let fn_unsafe = mk_fn(
            "bad_unsafe_scope",
            vec![],
            vec![Stmt {
                kind: StmtKind::Let {
                    name: "r".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        4,
                        ExprKind::UnsafeBlock(Block {
                            stmts: vec![Stmt {
                                kind: StmtKind::Let {
                                    name: "inner".into(),
                                    mutable: false,
                                    ty: None,
                                    init: mk_expr(1, ExprKind::IntLit(1), Span::new(5, 6)),
                                },
                                span: Span::new(4, 10),
                            }],
                            tail_expr: Some(Box::new(mk_expr(
                                3,
                                ExprKind::Borrow {
                                    mutable: false,
                                    expr: Box::new(mk_expr(
                                        2,
                                        ExprKind::Ident("inner".into()),
                                        Span::new(15, 20),
                                    )),
                                },
                                Span::new(14, 20),
                            ))),
                            span: Span::new(2, 22),
                        }),
                        Span::new(2, 22),
                    ),
                },
                span: Span::new(0, 23),
            }],
            None,
        );
        let errs = check_single_fn_borrows(&fn_unsafe, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0310"),
            "expected E0310 for UnsafeBlock inner local escape, got: {:?}",
            errs
        );
    }

    #[test]
    fn if_expr_merges_origins_and_promotes_borrows() {
        let mut typed = empty_typed();
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::Bool);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(9)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(10)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(11)), view_i64());

        // `let mut x = 1; let r = if true { &x } else { &x }; x = 2; return r;`
        // Should report BOTH E0307 (mutating borrowed x) AND E0309 (returning local ref).
        let f = mk_fn(
            "bad_if",
            vec![],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: None,
                        init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                    },
                    span: Span::new(0, 5),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "r".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            7,
                            ExprKind::IfExpr {
                                cond: Box::new(mk_expr(2, ExprKind::BoolLit(true), Span::new(10, 14))),
                                then_block: Block {
                                    stmts: vec![],
                                    tail_expr: Some(Box::new(mk_expr(
                                        4,
                                        ExprKind::Borrow {
                                            mutable: false,
                                            expr: Box::new(mk_expr(
                                                3,
                                                ExprKind::Ident("x".into()),
                                                Span::new(18, 19),
                                            )),
                                        },
                                        Span::new(17, 19),
                                    ))),
                                    span: Span::new(16, 20),
                                },
                                else_branch: Some(Box::new(mk_expr(
                                    6,
                                    ExprKind::Borrow {
                                        mutable: false,
                                        expr: Box::new(mk_expr(
                                            5,
                                            ExprKind::Ident("x".into()),
                                            Span::new(26, 27),
                                        )),
                                    },
                                    Span::new(25, 27),
                                ))),
                            },
                            Span::new(8, 28),
                        ),
                    },
                    span: Span::new(6, 29),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(9, ExprKind::Ident("x".into()), Span::new(30, 31)),
                        value: mk_expr(10, ExprKind::IntLit(2), Span::new(34, 35)),
                    },
                    span: Span::new(30, 36),
                },
                Stmt {
                    kind: StmtKind::Return(Some(mk_expr(
                        11,
                        ExprKind::Ident("r".into()),
                        Span::new(40, 41),
                    ))),
                    span: Span::new(38, 42),
                },
            ],
            None,
        );

        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0307"),
            "expected E0307 for mutating x borrowed via IfExpr, got: {:?}",
            errs
        );
        assert!(
            errs.iter().any(|d| d.code == "E0309"),
            "expected E0309 for returning IfExpr local ref, got: {:?}",
            errs
        );
    }

    #[test]
    fn enum_variant_and_match_propagate_origins_e0309() {
        let mut typed = empty_typed();
        typed.enums.insert(
            "MaybeRef".into(),
            EnumInfo {
                name: "MaybeRef".into(),
                generics: vec![],
                variants: vec![EnumVariantInfo {
                    name: "Has".into(),
                    tag: 0,
                    fields: vec![("0".into(), view_i64())],
                    tuple_fields: vec![view_i64()],
                    struct_fields: vec![],
                    is_struct: false,
                    is_tuple: true,
                }],
                span: Span::dummy(),
            },
        );
        let enum_ty = Type::Enum("MaybeRef".into());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), enum_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), enum_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), view_i64());
        let pat_span = Span::new(25, 26);
        typed
            .pattern_binding_types
            .insert((pat_span, "r".into()), view_i64());

        // `let x = 1; let m = MaybeRef::Has(&x); return match m { MaybeRef::Has(r) => r };`
        let f = mk_fn(
            "bad_match_enum",
            vec![],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "x".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                    },
                    span: Span::new(0, 5),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "m".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            4,
                            ExprKind::EnumVariant {
                                enum_name: Some("MaybeRef".into()),
                                variant: "Has".into(),
                                fields: EnumVariantInit::Tuple(vec![mk_expr(
                                    3,
                                    ExprKind::Borrow {
                                        mutable: false,
                                        expr: Box::new(mk_expr(
                                            2,
                                            ExprKind::Ident("x".into()),
                                            Span::new(14, 15),
                                        )),
                                    },
                                    Span::new(13, 15),
                                )]),
                            },
                            Span::new(8, 16),
                        ),
                    },
                    span: Span::new(6, 17),
                },
                Stmt {
                    kind: StmtKind::Return(Some(mk_expr(
                        7,
                        ExprKind::Match {
                            scrutinee: Box::new(mk_expr(
                                5,
                                ExprKind::Ident("m".into()),
                                Span::new(20, 21),
                            )),
                            arms: vec![MatchArm {
                                pat: Pattern {
                                    kind: PatternKind::TupleVariant {
                                        path: vec!["MaybeRef".into(), "Has".into()],
                                        fields: vec![Pattern {
                                            kind: PatternKind::Binding {
                                                name: "r".into(),
                                                mutable: false,
                                            },
                                            span: pat_span,
                                        }],
                                    },
                                    span: Span::new(22, 27),
                                },
                                guard: None,
                                body: mk_expr(6, ExprKind::Ident("r".into()), Span::new(30, 31)),
                                span: Span::new(22, 31),
                            }],
                        },
                        Span::new(18, 32),
                    ))),
                    span: Span::new(18, 33),
                },
            ],
            None,
        );

        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0309"),
            "expected E0309 for EnumVariant + Match local ref return, got: {:?}",
            errs
        );
    }

    #[test]
    fn method_call_records_and_promotes_receiver_borrow_e0307_and_e0309() {
        let mut typed = empty_typed();
        let holder_ty = Type::Struct("Holder".into());
        typed.structs.insert(
            "Holder".into(),
            StructInfo {
                name: "Holder".into(),
                attrs: StructAttrs::default(),
                fields: vec![("val".into(), Type::I64)],
                field_spans: HashMap::new(),
                span: Span::dummy(),
            },
        );
        typed.functions.insert(
            "Holder__get_ref".into(),
            FnSig {
                name: "Holder__get_ref".into(),
                is_unsafe: false,
                is_extern: false,
                extern_abi: None,
                is_async: false,
                params: vec![(
                    "self".into(),
                    false,
                    Type::Ref {
                        mutable: false,
                        inner: Box::new(holder_ty.clone()),
                    },
                )],
                return_type: view_i64(),
                multiversion: None,
                fast_math: false,
                span: Span::dummy(),
            },
        );
        typed
            .method_resolutions
            .insert((ModuleId::ROOT, LocalExprId(3)), ("Holder__get_ref".into(), Some(false)));

        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), holder_ty.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), holder_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), view_i64());

        // `let mut h = Holder { val: 1 }; let r = h.get_ref(); h.val = 999; return r;`
        let f = mk_fn(
            "bad_method_borrow",
            vec![],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "h".into(),
                        mutable: true,
                        ty: None,
                        init: mk_expr(
                            1,
                            ExprKind::StructLit {
                                name: "Holder".into(),
                                type_args: vec![],
                                fields: vec![("val".into(), mk_expr(10, ExprKind::IntLit(1), Span::new(5, 6)))],
                            },
                            Span::new(1, 8),
                        ),
                    },
                    span: Span::new(0, 9),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "r".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            3,
                            ExprKind::MethodCall {
                                receiver: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("h".into()),
                                    Span::new(12, 13),
                                )),
                                method: "get_ref".into(),
                                args: vec![],
                            },
                            Span::new(12, 22),
                        ),
                    },
                    span: Span::new(10, 23),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            5,
                            ExprKind::FieldAccess {
                                base: Box::new(mk_expr(
                                    4,
                                    ExprKind::Ident("h".into()),
                                    Span::new(24, 25),
                                )),
                                field: "val".into(),
                            },
                            Span::new(24, 29),
                        ),
                        value: mk_expr(6, ExprKind::IntLit(999), Span::new(32, 35)),
                    },
                    span: Span::new(24, 36),
                },
                Stmt {
                    kind: StmtKind::Return(Some(mk_expr(
                        7,
                        ExprKind::Ident("r".into()),
                        Span::new(38, 39),
                    ))),
                    span: Span::new(37, 40),
                },
            ],
            None,
        );

        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0307"),
            "expected E0307 for mutating h while method ref is live, got: {:?}",
            errs
        );
        assert!(
            errs.iter().any(|d| d.code == "E0309"),
            "expected E0309 for returning method ref to local h, got: {:?}",
            errs
        );
    }

    #[test]
    fn call_expr_fn_ptr_propagates_origins_and_borrows() {
        let mut typed = empty_typed();
        let fn_ptr_ty = Type::FnPtr {
            params: vec![view_i64()],
            ret: Box::new(view_i64()),
            effects: vec![],
            is_unsafe: false,
            is_extern: false,
        };
        typed.functions.insert(
            "bad_call_expr".into(),
            FnSig {
                name: "bad_call_expr".into(),
                is_unsafe: false,
                is_extern: false,
                extern_abi: None,
                is_async: false,
                params: vec![("f".into(), false, fn_ptr_ty.clone())],
                return_type: view_i64(),
                multiversion: None,
                fast_math: false,
                span: Span::dummy(),
            },
        );
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), fn_ptr_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), view_i64());

        // `let mut x = 1; let r = (f)(&x); x = 2; return r;`
        let f = mk_fn(
            "bad_call_expr",
            vec![Param {
                name: "f".into(),
                mutable: false,
                mode: ParamMode::default(),
                ty: TypeExpr {
                    kind: TypeExprKind::Unit,
                    span: Span::dummy(),
                },
                span: Span::dummy(),
            }],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: None,
                        init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                    },
                    span: Span::new(0, 5),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "r".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            5,
                            ExprKind::CallExpr {
                                callee: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("f".into()),
                                    Span::new(10, 11),
                                )),
                                args: vec![mk_expr(
                                    4,
                                    ExprKind::Borrow {
                                        mutable: false,
                                        expr: Box::new(mk_expr(
                                            3,
                                            ExprKind::Ident("x".into()),
                                            Span::new(13, 14),
                                        )),
                                    },
                                    Span::new(12, 14),
                                )],
                            },
                            Span::new(10, 15),
                        ),
                    },
                    span: Span::new(8, 16),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(6, ExprKind::Ident("x".into()), Span::new(18, 19)),
                        value: mk_expr(7, ExprKind::IntLit(2), Span::new(22, 23)),
                    },
                    span: Span::new(18, 24),
                },
                Stmt {
                    kind: StmtKind::Return(Some(mk_expr(
                        8,
                        ExprKind::Ident("r".into()),
                        Span::new(26, 27),
                    ))),
                    span: Span::new(25, 28),
                },
            ],
            None,
        );

        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0307"),
            "expected E0307 for mutating x borrowed via CallExpr, got: {:?}",
            errs
        );
        assert!(
            errs.iter().any(|d| d.code == "E0309"),
            "expected E0309 for returning CallExpr local ref, got: {:?}",
            errs
        );
    }

    #[test]
    fn let_pat_tuple_destructuring_propagates_origins_and_borrows() {
        let mut typed = empty_typed();
        let tuple_ty = Type::Tuple(vec![view_i64(), Type::I64]);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), view_i64());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), tuple_ty);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), view_i64());

        let r_span = Span::new(10, 11);
        let n_span = Span::new(13, 14);
        typed.pattern_binding_types.insert((r_span, "r".into()), view_i64());
        typed.pattern_binding_types.insert((n_span, "n".into()), Type::I64);

        // `let mut x = 1; let (r, n) = (&x, 2); x = 9; return r;`
        let f = mk_fn(
            "bad_let_pat",
            vec![],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "x".into(),
                        mutable: true,
                        ty: None,
                        init: mk_expr(1, ExprKind::IntLit(1), Span::new(1, 2)),
                    },
                    span: Span::new(0, 5),
                },
                Stmt {
                    kind: StmtKind::LetPat {
                        pat: Pattern {
                            kind: PatternKind::Tuple(vec![
                                Pattern {
                                    kind: PatternKind::Binding {
                                        name: "r".into(),
                                        mutable: false,
                                    },
                                    span: r_span,
                                },
                                Pattern {
                                    kind: PatternKind::Binding {
                                        name: "n".into(),
                                        mutable: false,
                                    },
                                    span: n_span,
                                },
                            ]),
                            span: Span::new(9, 15),
                        },
                        ty: None,
                        init: mk_expr(
                            5,
                            ExprKind::Tuple(vec![
                                mk_expr(
                                    3,
                                    ExprKind::Borrow {
                                        mutable: false,
                                        expr: Box::new(mk_expr(
                                            2,
                                            ExprKind::Ident("x".into()),
                                            Span::new(20, 21),
                                        )),
                                    },
                                    Span::new(19, 21),
                                ),
                                mk_expr(4, ExprKind::IntLit(2), Span::new(23, 24)),
                            ]),
                            Span::new(18, 25),
                        ),
                    },
                    span: Span::new(6, 26),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(6, ExprKind::Ident("x".into()), Span::new(28, 29)),
                        value: mk_expr(7, ExprKind::IntLit(9), Span::new(32, 33)),
                    },
                    span: Span::new(28, 34),
                },
                Stmt {
                    kind: StmtKind::Return(Some(mk_expr(
                        8,
                        ExprKind::Ident("r".into()),
                        Span::new(36, 37),
                    ))),
                    span: Span::new(35, 38),
                },
            ],
            None,
        );

        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0307"),
            "expected E0307 for mutating x borrowed via LetPat, got: {:?}",
            errs
        );
        assert!(
            errs.iter().any(|d| d.code == "E0309"),
            "expected E0309 for returning LetPat local ref, got: {:?}",
            errs
        );
    }

    fn mk_param_ast(name: &str, mutable: bool) -> Param {
        Param {
            name: name.to_string(),
            mutable,
            mode: ParamMode::default(),
            ty: TypeExpr {
                kind: TypeExprKind::Named("i64".to_string()),
                span: Span::dummy(),
            },
            span: Span::dummy(),
        }
    }

    fn register_fn_sig(typed: &mut TypedProgram, name: &str, params: Vec<(&str, bool, Type)>) {
        typed.functions.insert(
            name.to_string(),
            FnSig {
                name: name.to_string(),
                is_unsafe: false,
                is_extern: false,
                extern_abi: None,
                is_async: false,
                params: params
                    .into_iter()
                    .map(|(n, m, t)| (n.to_string(), m, t))
                    .collect(),
                return_type: Type::Unit,
                multiversion: None,
                fast_math: false,
                span: Span::dummy(),
            },
        );
    }

    #[test]
    fn for_loop_and_loop_stmt_and_loop_expr_reject_cross_iteration_move() {
        let box_i64 = Type::Box(Box::new(Type::I64));

        // 1. StmtKind::For moving outer Box<i64> across iterations (probe 3A)
        let mut typed = empty_typed();
        register_fn_sig(&mut typed, "bad_for", vec![("b", false, box_i64.clone())]);
        register_fn_sig(&mut typed, "bad_loop", vec![("b", false, box_i64.clone())]);
        register_fn_sig(
            &mut typed,
            "bad_loop_expr",
            vec![("b", false, box_i64.clone())],
        );
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
        let item_span = Span::new(10, 14);
        typed
            .pattern_binding_types
            .insert((item_span, "item".into()), box_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), box_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), box_i64.clone());

        let for_fn = mk_fn(
            "bad_for",
            vec![mk_param_ast("b", false)],
            vec![Stmt {
                kind: StmtKind::For {
                    pat: Pattern {
                        kind: PatternKind::Binding {
                            name: "item".into(),
                            mutable: false,
                        },
                        span: item_span,
                    },
                    iter: mk_expr(1, ExprKind::IntLit(0), Span::new(5, 6)),
                    body: Block {
                        stmts: vec![
                            // Cross-iteration move of outer `b`
                            Stmt {
                                kind: StmtKind::Let {
                                    name: "m".into(),
                                    mutable: false,
                                    ty: None,
                                    init: mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21)),
                                },
                                span: Span::new(16, 22),
                            },
                            // Double move of non-Copy loop variable `item` (resolved via pattern_binding_types)
                            Stmt {
                                kind: StmtKind::Let {
                                    name: "a1".into(),
                                    mutable: false,
                                    ty: None,
                                    init: mk_expr(
                                        3,
                                        ExprKind::Ident("item".into()),
                                        Span::new(25, 29),
                                    ),
                                },
                                span: Span::new(23, 30),
                            },
                            Stmt {
                                kind: StmtKind::Let {
                                    name: "a2".into(),
                                    mutable: false,
                                    ty: None,
                                    init: mk_expr(
                                        4,
                                        ExprKind::Ident("item".into()),
                                        Span::new(33, 37),
                                    ),
                                },
                                span: Span::new(31, 38),
                            },
                        ],
                        tail_expr: None,
                        span: Span::new(15, 40),
                    },
                },
                span: Span::new(0, 40),
            }],
            None,
        );
        let for_errs = check_single_fn_borrows(&for_fn, &typed);
        let e0301_count = for_errs.iter().filter(|d| d.code == "E0301").count();
        assert!(
            e0301_count >= 2,
            "expected E0301 for both outer `b` cross-iteration move and `item` double move, got: {:?}",
            for_errs
        );

        // 2. StmtKind::Loop moving outer Box<i64> (probe 3B)
        let loop_fn = mk_fn(
            "bad_loop",
            vec![mk_param_ast("b", false)],
            vec![Stmt {
                kind: StmtKind::Loop {
                    body: Block {
                        stmts: vec![Stmt {
                            kind: StmtKind::Let {
                                name: "m".into(),
                                mutable: false,
                                ty: None,
                                init: mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21)),
                            },
                            span: Span::new(16, 22),
                        }],
                        tail_expr: None,
                        span: Span::new(15, 25),
                    },
                },
                span: Span::new(0, 25),
            }],
            None,
        );
        let loop_errs = check_single_fn_borrows(&loop_fn, &typed);
        assert!(
            loop_errs.iter().any(|d| d.code == "E0301"),
            "expected E0301 for StmtKind::Loop cross-iteration move, got: {:?}",
            loop_errs
        );

        // 3. ExprKind::LoopExpr moving outer Box<i64>
        let loop_expr_fn = mk_fn(
            "bad_loop_expr",
            vec![mk_param_ast("b", false)],
            vec![Stmt {
                kind: StmtKind::Expr(mk_expr(
                    10,
                    ExprKind::LoopExpr(Block {
                        stmts: vec![Stmt {
                            kind: StmtKind::Let {
                                name: "m".into(),
                                mutable: false,
                                ty: None,
                                init: mk_expr(2, ExprKind::Ident("b".into()), Span::new(20, 21)),
                            },
                            span: Span::new(16, 22),
                        }],
                        tail_expr: None,
                        span: Span::new(15, 25),
                    }),
                    Span::new(0, 25),
                )),
                span: Span::new(0, 25),
            }],
            None,
        );
        let loop_expr_errs = check_single_fn_borrows(&loop_expr_fn, &typed);
        assert!(
            loop_expr_errs.iter().any(|d| d.code == "E0301"),
            "expected E0301 for ExprKind::LoopExpr cross-iteration move, got: {:?}",
            loop_expr_errs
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
    fn closure_param_double_move_and_capture_borrow_conflicts_and_nll() {
        let box_i64 = Type::Box(Box::new(Type::I64));

        // 1. Closure parameter double move (probe 3H)
        let mut typed = empty_typed();
        typed.expr_types.insert(
            (ModuleId::ROOT, LocalExprId(1)),
            Type::Closure {
                params: vec![box_i64.clone()],
                ret: Box::new(Type::Unit),
                effects: vec![],
                captures: Box::new(vec![]),
            },
        );
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(2)), box_i64.clone());
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(3)), box_i64.clone());

        let param_fn = mk_fn(
            "bad_closure_param",
            vec![],
            vec![Stmt {
                kind: StmtKind::Let {
                    name: "f".into(),
                    mutable: false,
                    ty: None,
                    init: mk_expr(
                        1,
                        ExprKind::Closure {
                            params: vec![("b".into(), None)],
                            body: Box::new(mk_expr(
                                4,
                                ExprKind::BlockExpr(Block {
                                    stmts: vec![
                                        Stmt {
                                            kind: StmtKind::Let {
                                                name: "x".into(),
                                                mutable: false,
                                                ty: None,
                                                init: mk_expr(
                                                    2,
                                                    ExprKind::Ident("b".into()),
                                                    Span::new(20, 21),
                                                ),
                                            },
                                            span: Span::new(15, 22),
                                        },
                                        Stmt {
                                            kind: StmtKind::Let {
                                                name: "y".into(),
                                                mutable: false,
                                                ty: None,
                                                init: mk_expr(
                                                    3,
                                                    ExprKind::Ident("b".into()),
                                                    Span::new(30, 31),
                                                ),
                                            },
                                            span: Span::new(25, 32),
                                        },
                                    ],
                                    tail_expr: None,
                                    span: Span::new(10, 35),
                                }),
                                Span::new(10, 35),
                            )),
                        },
                        Span::new(5, 35),
                    ),
                },
                span: Span::new(0, 36),
            }],
            None,
        );
        let param_errs = check_single_fn_borrows(&param_fn, &typed);
        assert!(
            param_errs.iter().any(|d| d.code == "E0301"),
            "expected E0301 for closure parameter double move, got: {:?}",
            param_errs
        );

        // 2. Closure capture conflict (probe 2D: mutate `x` while `f` is live -> E0307)
        let mut ctyped = empty_typed();
        register_fn_sig(
            &mut ctyped,
            "bad_closure_capture",
            vec![("x", true, Type::I64)],
        );
        register_fn_sig(
            &mut ctyped,
            "good_closure_nll",
            vec![("x", true, Type::I64)],
        );
        ctyped.expr_types.insert(
            (ModuleId::ROOT, LocalExprId(1)),
            Type::Closure {
                params: vec![],
                ret: Box::new(Type::I64),
                effects: vec![],
                captures: Box::new(vec![("x".into(), Type::I64)]),
            },
        );
        ctyped
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        ctyped
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        ctyped
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
        ctyped
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);

        let conflict_fn = mk_fn(
            "bad_closure_capture",
            vec![mk_param_ast("x", true)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "f".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            1,
                            ExprKind::Closure {
                                params: vec![],
                                body: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("x".into()),
                                    Span::new(15, 16),
                                )),
                            },
                            Span::new(10, 17),
                        ),
                    },
                    span: Span::new(0, 18),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(3, ExprKind::Ident("x".into()), Span::new(20, 21)),
                        value: mk_expr(4, ExprKind::IntLit(99), Span::new(24, 26)),
                    },
                    span: Span::new(20, 27),
                },
                Stmt {
                    kind: StmtKind::Expr(mk_expr(
                        5,
                        ExprKind::Call {
                            callee: "f".into(),
                            args: vec![],
                            type_args: vec![],
                        },
                        Span::new(30, 33),
                    )),
                    span: Span::new(30, 34),
                },
            ],
            None,
        );
        let conflict_errs = check_single_fn_borrows(&conflict_fn, &ctyped);
        assert!(
            conflict_errs.iter().any(|d| d.code == "E0307"),
            "expected E0307 for mutating `x` while captured by live closure `f`, got: {:?}",
            conflict_errs
        );

        // 3. Valid NLL release: mutating `x` AFTER `f()`'s last use must pass
        let nll_fn = mk_fn(
            "good_closure_nll",
            vec![mk_param_ast("x", true)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "f".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            1,
                            ExprKind::Closure {
                                params: vec![],
                                body: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("x".into()),
                                    Span::new(15, 16),
                                )),
                            },
                            Span::new(10, 17),
                        ),
                    },
                    span: Span::new(0, 18),
                },
                Stmt {
                    kind: StmtKind::Expr(mk_expr(
                        5,
                        ExprKind::Call {
                            callee: "f".into(),
                            args: vec![],
                            type_args: vec![],
                        },
                        Span::new(20, 23),
                    )),
                    span: Span::new(20, 24),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(3, ExprKind::Ident("x".into()), Span::new(30, 31)),
                        value: mk_expr(4, ExprKind::IntLit(99), Span::new(34, 36)),
                    },
                    span: Span::new(30, 37),
                },
            ],
            None,
        );
        let nll_errs = check_single_fn_borrows(&nll_fn, &ctyped);
        assert!(
            nll_errs.is_empty(),
            "expected mutating `x` after closure `f`'s last use to pass, got: {:?}",
            nll_errs
        );
    }

    #[test]
    fn method_receiver_imm_ref_rejected_even_when_binding_is_mut_e0304() {
        let counter_ty = Type::Struct("Counter".into());
        let imm_counter_ref = Type::Ref {
            mutable: false,
            inner: Box::new(counter_ty.clone()),
        };
        let mut_counter_ref = Type::Ref {
            mutable: true,
            inner: Box::new(counter_ty.clone()),
        };

        let mut typed = empty_typed();
        typed.structs.insert(
            "Counter".into(),
            ichor_typeck::StructInfo {
                name: "Counter".into(),
                attrs: StructAttrs::default(),
                fields: vec![("val".into(), Type::I64)],
                field_spans: HashMap::new(),
                span: Span::dummy(),
            },
        );
        typed.functions.insert(
            "Counter__inc".into(),
            ichor_typeck::FnSig {
                name: "Counter__inc".into(),
                is_unsafe: false,
                is_extern: false,
                extern_abi: None,
                is_async: false,
                params: vec![("self".into(), false, mut_counter_ref)],
                return_type: Type::Unit,
                multiversion: None,
                fast_math: false,
                span: Span::dummy(),
            },
        );
        typed
            .method_resolutions
            .insert((ModuleId::ROOT, LocalExprId(2)), ("Counter__inc".into(), None));
        typed
            .method_receiver_modes
            .insert((ModuleId::ROOT, LocalExprId(2)), ReceiverMode::MutRef);
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(1)), imm_counter_ref);
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(2)), Type::Unit);

        // `fn bump(mut r: &Counter) { r.inc(); }`
        let f = mk_fn(
            "bump",
            vec![Param {
                name: "r".into(),
                mutable: true,
                mode: ParamMode::Mut,
                ty: TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable: false,
                        inner: Box::new(TypeExpr {
                            kind: TypeExprKind::Named("Counter".into()),
                            span: Span::new(10, 17),
                        }),
                    },
                    span: Span::new(9, 17),
                },
                span: Span::new(5, 17),
            }],
            vec![Stmt {
                kind: StmtKind::Expr(mk_expr(
                    2,
                    ExprKind::MethodCall {
                        receiver: Box::new(mk_expr(
                            1,
                            ExprKind::Ident("r".into()),
                            Span::new(20, 21),
                        )),
                        method: "inc".into(),
                        args: vec![],
                    },
                    Span::new(20, 27),
                )),
                span: Span::new(20, 28),
            }],
            None,
        );

        let errs = check_single_fn_borrows(&f, &typed);
        assert!(
            errs.iter().any(|d| d.code == "E0304"),
            "expected E0304 when calling &mut self method on `mut r: &Counter`, got: {:?}",
            errs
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
    fn owned_self_method_moves_receiver_and_rejects_ref_arg_alias() {
        let holder_ty = Type::Struct("Holder".into());
        let ref_holder_ty = Type::Ref {
            mutable: false,
            inner: Box::new(holder_ty.clone()),
        };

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
        register_fn_sig(
            &mut typed,
            "Holder__consume",
            vec![
                ("self", false, holder_ty.clone()),
                ("other", false, ref_holder_ty.clone()),
            ],
        );
        register_fn_sig(&mut typed, "bad_alias", vec![("s", false, holder_ty.clone())]);
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(1)), holder_ty.clone());
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(2)), holder_ty.clone());
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(3)), ref_holder_ty.clone());
        typed
            .method_resolutions
            .insert((ModuleId::ROOT, LocalExprId(4)), ("Holder__consume".into(), None));

        // s.consume(&s)
        let bad_fn = mk_fn(
            "bad_alias",
            vec![mk_param_ast("s", false)],
            vec![Stmt {
                kind: StmtKind::Expr(mk_expr(
                    4,
                    ExprKind::MethodCall {
                        receiver: Box::new(mk_expr(1, ExprKind::Ident("s".into()), Span::new(0, 1))),
                        method: "consume".into(),
                        args: vec![mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("s".into()),
                                    Span::new(11, 12),
                                )),
                            },
                            Span::new(10, 12),
                        )],
                    },
                    Span::new(0, 13),
                )),
                span: Span::new(0, 13),
            }],
            None,
        );

        let errs = check_single_fn_borrows(&bad_fn, &typed);
        assert!(
            errs.iter()
                .any(|d| matches!(d.code, "E0301" | "E0306" | "E0308")),
            "expected ownership/borrow conflict for `s.consume(&s)`, got: {errs:?}"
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

    #[test]
    fn indirect_write_box_and_mut_ref_and_field_reject_e0307_and_allow_after_nll() {
        let box_i64 = Type::Box(Box::new(Type::I64));
        let ref_i64 = Type::Ref {
            mutable: false,
            inner: Box::new(Type::I64),
        };
        let mut_ref_i64 = Type::Ref {
            mutable: true,
            inner: Box::new(Type::I64),
        };
        let point_ty = Type::Struct("Point".into());
        let box_point = Type::Box(Box::new(point_ty.clone()));
        let mut_ref_point = Type::Ref {
            mutable: true,
            inner: Box::new(point_ty.clone()),
        };

        // 1. Probe 3A: `*b = 2` while `r = &*b` is live -> E0307
        let mut t3a = empty_typed();
        register_fn_sig(&mut t3a, "p3a", vec![("b", true, box_i64.clone())]);
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), box_i64.clone());
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), box_i64.clone());
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        t3a.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());

        let f3a = mk_fn(
            "p3a",
            vec![mk_param_ast("b", true)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "r".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::Deref(Box::new(mk_expr(
                                        1,
                                        ExprKind::Ident("b".into()),
                                        Span::new(10, 11),
                                    ))),
                                    Span::new(9, 11),
                                )),
                            },
                            Span::new(8, 11),
                        ),
                    },
                    span: Span::new(0, 12),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            5,
                            ExprKind::Deref(Box::new(mk_expr(
                                4,
                                ExprKind::Ident("b".into()),
                                Span::new(21, 22),
                            ))),
                            Span::new(20, 22),
                        ),
                        value: mk_expr(6, ExprKind::IntLit(2), Span::new(25, 26)),
                    },
                    span: Span::new(20, 27),
                },
                Stmt {
                    kind: StmtKind::Expr(mk_expr(
                        7,
                        ExprKind::Ident("r".into()),
                        Span::new(30, 31),
                    )),
                    span: Span::new(30, 32),
                },
            ],
            None,
        );
        let e3a = check_single_fn_borrows(&f3a, &t3a);
        assert!(
            e3a.iter().any(|d| d.code == "E0307"),
            "expected E0307 for *b = 2 while &*b is live, got: {:?}",
            e3a
        );

        // Valid NLL control: use `r` before `*b = 2` -> OK
        let f3a_ok = mk_fn(
            "p3a",
            vec![mk_param_ast("b", true)],
            vec![
                f3a.body.stmts[0].clone(),
                f3a.body.stmts[2].clone(),
                f3a.body.stmts[1].clone(),
            ],
            None,
        );
        let e3a_ok = check_single_fn_borrows(&f3a_ok, &t3a);
        assert!(
            e3a_ok.is_empty(),
            "expected *b = 2 after &*b expires to pass, got: {:?}",
            e3a_ok
        );

        // 2. Probe 3B: `*r = 2` while `s = &*r` is live -> E0307
        let mut t3b = empty_typed();
        register_fn_sig(&mut t3b, "p3b", vec![("r", false, mut_ref_i64.clone())]);
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), mut_ref_i64.clone());
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), mut_ref_i64.clone());
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        t3b.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());

        let f3b = mk_fn(
            "p3b",
            vec![mk_param_ast("r", false)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "s".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::Deref(Box::new(mk_expr(
                                        1,
                                        ExprKind::Ident("r".into()),
                                        Span::new(10, 11),
                                    ))),
                                    Span::new(9, 11),
                                )),
                            },
                            Span::new(8, 11),
                        ),
                    },
                    span: Span::new(0, 12),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            5,
                            ExprKind::Deref(Box::new(mk_expr(
                                4,
                                ExprKind::Ident("r".into()),
                                Span::new(21, 22),
                            ))),
                            Span::new(20, 22),
                        ),
                        value: mk_expr(6, ExprKind::IntLit(2), Span::new(25, 26)),
                    },
                    span: Span::new(20, 27),
                },
                Stmt {
                    kind: StmtKind::Expr(mk_expr(
                        7,
                        ExprKind::Ident("s".into()),
                        Span::new(30, 31),
                    )),
                    span: Span::new(30, 32),
                },
            ],
            None,
        );
        let e3b = check_single_fn_borrows(&f3b, &t3b);
        assert!(
            e3b.iter().any(|d| d.code == "E0307"),
            "expected E0307 for *r = 2 while &*r is live, got: {:?}",
            e3b
        );

        // 3. Probe 3C: `r.x = 2` while `s = &r.x` is live -> E0307
        let mut t3c = empty_typed();
        register_fn_sig(&mut t3c, "p3c", vec![("r", false, mut_ref_point.clone())]);
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), mut_ref_point.clone());
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), mut_ref_point.clone());
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        t3c.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());

        let f3c = mk_fn(
            "p3c",
            vec![mk_param_ast("r", false)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "s".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::FieldAccess {
                                        base: Box::new(mk_expr(
                                            1,
                                            ExprKind::Ident("r".into()),
                                            Span::new(10, 11),
                                        )),
                                        field: "x".into(),
                                    },
                                    Span::new(10, 13),
                                )),
                            },
                            Span::new(9, 13),
                        ),
                    },
                    span: Span::new(0, 14),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            5,
                            ExprKind::FieldAccess {
                                base: Box::new(mk_expr(
                                    4,
                                    ExprKind::Ident("r".into()),
                                    Span::new(20, 21),
                                )),
                                field: "x".into(),
                            },
                            Span::new(20, 23),
                        ),
                        value: mk_expr(6, ExprKind::IntLit(2), Span::new(26, 27)),
                    },
                    span: Span::new(20, 28),
                },
                Stmt {
                    kind: StmtKind::Expr(mk_expr(
                        7,
                        ExprKind::Ident("s".into()),
                        Span::new(30, 31),
                    )),
                    span: Span::new(30, 32),
                },
            ],
            None,
        );
        let e3c = check_single_fn_borrows(&f3c, &t3c);
        assert!(
            e3c.iter().any(|d| d.code == "E0307"),
            "expected E0307 for r.x = 2 while &r.x is live, got: {:?}",
            e3c
        );

        // 4. Disjoint Box<Point> field write: `(*b).y = 2` while `s = &(*b).x` is live -> OK
        let mut tdisj = empty_typed();
        register_fn_sig(&mut tdisj, "disj", vec![("b", true, box_point.clone())]);
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), box_point.clone());
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), point_ty.clone());
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), Type::I64);
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), ref_i64.clone());
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), box_point.clone());
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), point_ty.clone());
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), Type::I64);
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), Type::I64);
        tdisj.expr_types.insert((ModuleId::ROOT, LocalExprId(9)), ref_i64.clone());

        let fdisj = mk_fn(
            "disj",
            vec![mk_param_ast("b", true)],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "s".into(),
                        mutable: false,
                        ty: None,
                        init: mk_expr(
                            4,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    3,
                                    ExprKind::FieldAccess {
                                        base: Box::new(mk_expr(
                                            2,
                                            ExprKind::Deref(Box::new(mk_expr(
                                                1,
                                                ExprKind::Ident("b".into()),
                                                Span::new(10, 11),
                                            ))),
                                            Span::new(9, 11),
                                        )),
                                        field: "x".into(),
                                    },
                                    Span::new(9, 13),
                                )),
                            },
                            Span::new(8, 13),
                        ),
                    },
                    span: Span::new(0, 14),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(
                            7,
                            ExprKind::FieldAccess {
                                base: Box::new(mk_expr(
                                    6,
                                    ExprKind::Deref(Box::new(mk_expr(
                                        5,
                                        ExprKind::Ident("b".into()),
                                        Span::new(21, 22),
                                    ))),
                                    Span::new(20, 22),
                                )),
                                field: "y".into(),
                            },
                            Span::new(20, 24),
                        ),
                        value: mk_expr(8, ExprKind::IntLit(2), Span::new(27, 28)),
                    },
                    span: Span::new(20, 29),
                },
                Stmt {
                    kind: StmtKind::Expr(mk_expr(
                        9,
                        ExprKind::Ident("s".into()),
                        Span::new(30, 31),
                    )),
                    span: Span::new(30, 32),
                },
            ],
            None,
        );
        let edisj = check_single_fn_borrows(&fdisj, &tdisj);
        assert!(
            edisj.is_empty(),
            "expected disjoint Box<Point> field write to pass, got: {:?}",
            edisj
        );
    }

    #[test]
    fn builtin_vec_push_enforces_e0303_and_e0305_via_receiver_mode() {
        let vec_ty = Type::Generic {
            name: "Vec".into(),
            args: vec![Type::I64],
        };
        let mut typed = empty_typed();
        typed
            .method_receiver_modes
            .insert((ModuleId::ROOT, LocalExprId(3)), ReceiverMode::MutRef);
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(1)), vec_ty.clone());
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed
            .expr_types
            .insert((ModuleId::ROOT, LocalExprId(3)), Type::Unit);

        // Immutable owned `v: Vec<i64>` calling `v.push(1)` -> E0303
        let f_imm = mk_fn(
            "push_imm",
            vec![Param {
                name: "v".into(),
                mutable: false,
                mode: ParamMode::Borrow,
                ty: TypeExpr {
                    kind: TypeExprKind::Generic {
                        name: "Vec".into(),
                        args: vec![TypeArg::Type(TypeExpr {
                            kind: TypeExprKind::Named("i64".into()),
                            span: Span::new(5, 8),
                        })],
                    },
                    span: Span::new(1, 9),
                },
                span: Span::new(0, 9),
            }],
            vec![Stmt {
                kind: StmtKind::Expr(mk_expr(
                    3,
                    ExprKind::MethodCall {
                        receiver: Box::new(mk_expr(
                            1,
                            ExprKind::Ident("v".into()),
                            Span::new(12, 13),
                        )),
                        method: "push".into(),
                        args: vec![mk_expr(2, ExprKind::IntLit(1), Span::new(19, 20))],
                    },
                    Span::new(12, 21),
                )),
                span: Span::new(12, 22),
            }],
            None,
        );
        let imm_errs = check_single_fn_borrows(&f_imm, &typed);
        assert!(
            imm_errs.iter().any(|d| d.code == "E0303"),
            "expected E0303 for Vec::push on immutable Vec binding, got: {:?}",
            imm_errs
        );
    }

    #[test]
    fn loop_expr_break_val_propagates_origins_e0310_and_isolates_nested_loops() {
        let ref_i64 = Type::Ref {
            mutable: false,
            inner: Box::new(Type::I64),
        };

        // 1. Probe 5A: `r = loop { let inner = 42; break &inner; }` -> E0310
        let mut typed = empty_typed();
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), ref_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), ref_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(6)), Type::I64);
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(7)), ref_i64.clone());
        typed.expr_types.insert((ModuleId::ROOT, LocalExprId(8)), ref_i64.clone());

        let bad_fn = mk_fn(
            "bad_loop_escape",
            vec![],
            vec![
                Stmt {
                    kind: StmtKind::Let {
                        name: "outer".into(),
                        mutable: true,
                        ty: None,
                        init: mk_expr(1, ExprKind::IntLit(1), Span::new(10, 11)),
                    },
                    span: Span::new(0, 12),
                },
                Stmt {
                    kind: StmtKind::Let {
                        name: "r".into(),
                        mutable: true,
                        ty: None,
                        init: mk_expr(
                            3,
                            ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(mk_expr(
                                    2,
                                    ExprKind::Ident("outer".into()),
                                    Span::new(21, 26),
                                )),
                            },
                            Span::new(20, 26),
                        ),
                    },
                    span: Span::new(15, 27),
                },
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(4, ExprKind::Ident("r".into()), Span::new(30, 31)),
                        value: mk_expr(
                            8,
                            ExprKind::LoopExpr(Block {
                                stmts: vec![
                                    Stmt {
                                        kind: StmtKind::Let {
                                            name: "inner".into(),
                                            mutable: false,
                                            ty: None,
                                            init: mk_expr(
                                                5,
                                                ExprKind::IntLit(42),
                                                Span::new(45, 47),
                                            ),
                                        },
                                        span: Span::new(35, 48),
                                    },
                                    Stmt {
                                        kind: StmtKind::BreakVal(Some(mk_expr(
                                            7,
                                            ExprKind::Borrow {
                                                mutable: false,
                                                expr: Box::new(mk_expr(
                                                    6,
                                                    ExprKind::Ident("inner".into()),
                                                    Span::new(56, 61),
                                                )),
                                            },
                                            Span::new(55, 61),
                                        ))),
                                        span: Span::new(50, 62),
                                    },
                                ],
                                tail_expr: None,
                                span: Span::new(33, 65),
                            }),
                            Span::new(33, 65),
                        ),
                    },
                    span: Span::new(30, 66),
                },
            ],
            None,
        );
        let bad_errs = check_single_fn_borrows(&bad_fn, &typed);
        assert!(
            bad_errs.iter().any(|d| d.code == "E0310"),
            "expected E0310 for escaping &inner from LoopExpr, got: {:?}",
            bad_errs
        );

        // 2. Nested StmtKind::Loop inside LoopExpr does not leak &inner into outer LoopExpr
        let mut tnested = typed.clone();
        tnested.expr_types.insert((ModuleId::ROOT, LocalExprId(9)), Type::I64);
        tnested.expr_types.insert((ModuleId::ROOT, LocalExprId(10)), ref_i64.clone());
        let nested_ok_fn = mk_fn(
            "nested_loop_isolated",
            vec![],
            vec![
                bad_fn.body.stmts[0].clone(),
                bad_fn.body.stmts[1].clone(),
                Stmt {
                    kind: StmtKind::Assign {
                        target: mk_expr(4, ExprKind::Ident("r".into()), Span::new(30, 31)),
                        value: mk_expr(
                            8,
                            ExprKind::LoopExpr(Block {
                                stmts: vec![
                                    Stmt {
                                        kind: StmtKind::Let {
                                            name: "inner".into(),
                                            mutable: false,
                                            ty: None,
                                            init: mk_expr(
                                                5,
                                                ExprKind::IntLit(42),
                                                Span::new(45, 47),
                                            ),
                                        },
                                        span: Span::new(35, 48),
                                    },
                                    Stmt {
                                        kind: StmtKind::Loop {
                                            body: Block {
                                                stmts: vec![Stmt {
                                                    kind: StmtKind::BreakVal(Some(mk_expr(
                                                        7,
                                                        ExprKind::Borrow {
                                                            mutable: false,
                                                            expr: Box::new(mk_expr(
                                                                6,
                                                                ExprKind::Ident("inner".into()),
                                                                Span::new(56, 61),
                                                            )),
                                                        },
                                                        Span::new(55, 61),
                                                    ))),
                                                    span: Span::new(50, 62),
                                                }],
                                                tail_expr: None,
                                                span: Span::new(49, 63),
                                            },
                                        },
                                        span: Span::new(49, 63),
                                    },
                                    Stmt {
                                        kind: StmtKind::BreakVal(Some(mk_expr(
                                            10,
                                            ExprKind::Borrow {
                                                mutable: false,
                                                expr: Box::new(mk_expr(
                                                    9,
                                                    ExprKind::Ident("outer".into()),
                                                    Span::new(71, 76),
                                                )),
                                            },
                                            Span::new(70, 76),
                                        ))),
                                        span: Span::new(65, 77),
                                    },
                                ],
                                tail_expr: None,
                                span: Span::new(33, 80),
                            }),
                            Span::new(33, 80),
                        ),
                    },
                    span: Span::new(30, 81),
                },
            ],
            None,
        );
        let nested_errs = check_single_fn_borrows(&nested_ok_fn, &tnested);
        assert!(
            nested_errs.is_empty(),
            "expected nested StmtKind::Loop break not to leak into outer LoopExpr, got: {:?}",
            nested_errs
        );
    }

    #[test]
    fn for_loop_iter_and_iter_mut_hold_collection_borrow_and_release_after_loop() {
        let vec_i64 = Type::Generic {
            name: "Vec".into(),
            args: vec![Type::I64],
        };
        let iter_i64 = Type::Generic {
            name: "Iter".into(),
            args: vec![Type::I64],
        };
        let iter_mut_i64 = Type::Generic {
            name: "IterMut".into(),
            args: vec![Type::I64],
        };

        let make_for_fn = |iter_method: &str, iter_ty: Type, push_inside: bool| {
            let mut typed = empty_typed();
            register_fn_sig(&mut typed, "test_for", vec![("v", true, vec_i64.clone())]);
            typed.expr_types.insert((ModuleId::ROOT, LocalExprId(1)), vec_i64.clone());
            typed.expr_types.insert((ModuleId::ROOT, LocalExprId(2)), iter_ty);
            typed.expr_types.insert((ModuleId::ROOT, LocalExprId(3)), vec_i64.clone());
            typed.expr_types.insert((ModuleId::ROOT, LocalExprId(4)), Type::I64);
            typed.expr_types.insert((ModuleId::ROOT, LocalExprId(5)), Type::Unit);

            let push_stmt = Stmt {
                kind: StmtKind::Expr(mk_expr(
                    5,
                    ExprKind::MethodCall {
                        receiver: Box::new(mk_expr(
                            3,
                            ExprKind::Ident("v".into()),
                            Span::new(30, 31),
                        )),
                        method: "push".into(),
                        args: vec![mk_expr(4, ExprKind::IntLit(2), Span::new(37, 38))],
                    },
                    Span::new(30, 39),
                )),
                span: Span::new(30, 40),
            };

            let for_stmt = Stmt {
                kind: StmtKind::For {
                    pat: Pattern {
                        kind: PatternKind::Binding {
                            name: "x".into(),
                            mutable: false,
                        },
                        span: Span::new(5, 6),
                    },
                    iter: mk_expr(
                        2,
                        ExprKind::MethodCall {
                            receiver: Box::new(mk_expr(
                                1,
                                ExprKind::Ident("v".into()),
                                Span::new(10, 11),
                            )),
                            method: iter_method.into(),
                            args: vec![],
                        },
                        Span::new(10, 20),
                    ),
                    body: Block {
                        stmts: if push_inside {
                            vec![push_stmt.clone()]
                        } else {
                            vec![]
                        },
                        tail_expr: None,
                        span: Span::new(22, 45),
                    },
                },
                span: Span::new(0, 45),
            };

            let mut stmts = vec![for_stmt];
            if !push_inside {
                stmts.push(push_stmt);
            }

            let f = mk_fn("test_for", vec![mk_param_ast("v", true)], stmts, None);
            check_single_fn_borrows(&f, &typed)
        };

        let iter_bad = make_for_fn("iter", iter_i64.clone(), true);
        assert!(
            iter_bad.iter().any(|d| d.code == "E0305"),
            "expected E0305 for v.push(2) inside for x in v.iter(), got: {:?}",
            iter_bad
        );

        let iter_mut_bad = make_for_fn("iter_mut", iter_mut_i64.clone(), true);
        assert!(
            iter_mut_bad.iter().any(|d| d.code == "E0305"),
            "expected E0305 for v.push(2) inside for x in v.iter_mut(), got: {:?}",
            iter_mut_bad
        );

        let iter_ok = make_for_fn("iter", iter_i64, false);
        assert!(
            iter_ok.is_empty(),
            "expected v.push(2) after for x in v.iter() exits to pass, got: {:?}",
            iter_ok
        );

        let iter_mut_ok = make_for_fn("iter_mut", iter_mut_i64, false);
        assert!(
            iter_mut_ok.is_empty(),
            "expected v.push(2) after for x in v.iter_mut() exits to pass, got: {:?}",
            iter_mut_ok
        );
    }
}
