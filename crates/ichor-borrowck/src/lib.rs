use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ichor_ast::*;
use ichor_span::{Diagnostic, Span};
use ichor_typeck::{Type, TypedProgram};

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
    uses_normative_modes: bool,
) -> Vec<Diagnostic> {
    let mut checker = BorrowChecker::with_modes(typed, expr_types, param_modes, uses_normative_modes);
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
    uses_normative_modes: &mut bool,
) {
    for (idx, it) in items.iter().enumerate() {
        let report_idx = root_idx.unwrap_or(idx);
        let included = item_mask
            .and_then(|m| m.get(report_idx).copied())
            .unwrap_or(true);
        match it {
            Item::Function(f) => {
                let modes: Vec<ParamMode> = f.params.iter().map(|p| p.mode).collect();
                if modes.iter().any(|m| *m == ParamMode::Move)
                    || !f.generics.is_empty()
                    || !f.fails.is_empty()
                    || !f.needs.is_empty()
                    || f.params
                        .iter()
                        .any(|p| matches!(p.ty.kind, TypeExprKind::Generic { .. }))
                {
                    *uses_normative_modes = true;
                }
                param_modes.insert(f.name.clone(), modes);
                if included {
                    fns.push(f);
                }
            }
            Item::Impl(imp) => {
                *uses_normative_modes = true;
                for m in &imp.methods {
                    if included {
                        fns.push(m);
                    }
                }
            }
            Item::Trait(_)
            | Item::Effect(_)
            | Item::TypeAlias(_)
            | Item::Const(_) => {
                *uses_normative_modes = true;
            }
            Item::Enum(_) => {}
            Item::Mod(m) => {
                *uses_normative_modes = true;
                if let Some(sub) = &m.items {
                    collect_fns_and_modes(
                        sub,
                        item_mask,
                        Some(report_idx),
                        fns,
                        param_modes,
                        uses_normative_modes,
                    );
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
    let mut uses_normative_modes = false;
    collect_fns_and_modes(
        &program.items,
        item_mask,
        None,
        &mut fns,
        &mut param_modes,
        &mut uses_normative_modes,
    );

    let mut errors = Vec::new();
    if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = (fns.len() + num_threads - 1) / num_threads;
        let pm_ref = &param_modes;
        let results: Vec<Vec<Diagnostic>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut local_errs = Vec::new();
                    for f in chunk {
                        let mut checker =
                            BorrowChecker::with_modes(typed, &typed.expr_types, Some(pm_ref), uses_normative_modes);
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
            let mut checker = BorrowChecker::with_modes(
                typed,
                &typed.expr_types,
                Some(&param_modes),
                uses_normative_modes,
            );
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

struct BorrowChecker<'a> {
    typed: &'a TypedProgram,
    expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
    param_modes: Option<&'a HashMap<String, Vec<ParamMode>>>,
    uses_normative_modes: bool,
    scopes: Vec<HashMap<String, VarInfo>>,
    concurrency_scopes: Vec<(String, usize)>,
    provide_depth: usize,
    errors: Vec<Diagnostic>,
}

impl<'a> BorrowChecker<'a> {
    fn new(typed: &'a TypedProgram) -> Self {
        Self::with_modes(typed, &typed.expr_types, None, false)
    }

    fn with_modes(
        typed: &'a TypedProgram,
        expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
        param_modes: Option<&'a HashMap<String, Vec<ParamMode>>>,
        uses_normative_modes: bool,
    ) -> Self {
        Self {
            typed,
            expr_types,
            param_modes,
            uses_normative_modes,
            scopes: vec![HashMap::new()],
            concurrency_scopes: Vec::new(),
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
            Type::Generic { args, .. } => args
                .iter()
                .any(|a| self.type_contains_ref_inner(a, visited)),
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
        self.check_block(&f.body, true);
    }

    fn bind_pattern_vars(&mut self, pat: &Pattern, ty: &Type, decl_span: Span) {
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
                            origins: BTreeSet::new(),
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
                    self.bind_pattern_vars(p, &pt, decl_span);
                }
            }
            PatternKind::Slice(ps) => {
                let elem_ty = match peeled {
                    Type::Array { elem, .. } | Type::Slice(elem) => elem.as_ref().clone(),
                    _ => Type::Unit,
                };
                for p in ps {
                    self.bind_pattern_vars(p, &elem_ty, decl_span);
                }
            }
            PatternKind::TupleVariant { path, fields } => {
                let variant_name = path.last().map(|s| s.as_str()).unwrap_or("");
                let mut field_tys: Vec<Type> = Vec::new();
                if let Type::Generic { name, args } = peeled {
                    if name == "Option" && variant_name == "Some" && !args.is_empty() {
                        field_tys.push(args[0].clone());
                    } else if name == "Result" && variant_name == "Ok" && !args.is_empty() {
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
                    self.bind_pattern_vars(p, &ft, decl_span);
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
                        self.bind_pattern_vars(p, &fty, decl_span);
                    } else {
                        let resolved_ty = self
                            .typed
                            .pattern_binding_types
                            .get(&(pat.span, fname.clone()))
                            .cloned()
                            .unwrap_or(fty);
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
                                    origins: BTreeSet::new(),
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
                    self.bind_pattern_vars(first, ty, decl_span);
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

    fn check_block(&mut self, block: &Block, is_fn_body: bool) {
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
                self.check_expr(init, false);
                self.bind_pattern_vars(pat, &ty, stmt.span);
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
                        let val_origins = self.infer_expr_origins(value);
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
                const MAX_WHILE_FIXPOINT_ITERS: usize = 8;
                self.check_expr(cond, false);
                let before_loop = self.scopes.clone();
                let err_count_before = self.errors.len();
                let mut current_state = before_loop;
                let mut converged = false;

                // Run a bounded monotonic fixed-point analysis over VarState, moved_paths,
                // origins, and active borrows to catch cross-iteration use-after-move and
                // loop-carried mutable aliasing while remaining O(1) bounded per loop.
                for iter in 0..MAX_WHILE_FIXPOINT_ITERS {
                    let existing_err_keys: HashSet<(&'static str, Span)> = self.errors
                        [err_count_before..]
                        .iter()
                        .map(|d| (d.code, d.span))
                        .collect();
                    let err_mark = self.errors.len();

                    self.scopes = current_state.clone();
                    if iter > 0 {
                        self.check_expr(cond, false);
                    }
                    self.check_block(body, false);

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
                            "borrow or origin state in `while` loop did not converge within iteration bound",
                            stmt.span,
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
            StmtKind::For { pat, iter, body } => {
                self.check_expr(iter, false);
                let before_loop = self.scopes.clone();
                self.scopes.push(HashMap::new());
                self.bind_pattern_vars(pat, &Type::Unit, pat.span);
                self.check_block(body, false);
                self.scopes.pop();
                let after_loop = self.scopes.clone();
                self.scopes = merge_branch_states(after_loop, before_loop);
            }
            StmtKind::Loop { body } => {
                let before_loop = self.scopes.clone();
                self.check_block(body, false);
                let after_loop = self.scopes.clone();
                self.scopes = merge_branch_states(after_loop, before_loop);
            }
            StmtKind::Scope { body } => {
                let scope_entry_depth = self.scopes.len().saturating_sub(1);
                let scope_holder = format!("__scope_tasks_{}", self.concurrency_scopes.len());
                self.concurrency_scopes
                    .push((scope_holder.clone(), scope_entry_depth));
                self.check_block(body, false);
                self.concurrency_scopes.pop();
                self.release_borrows_held_by(&scope_holder);
            }
            StmtKind::Return(opt_expr) => {
                if let Some(e) = opt_expr {
                    self.check_expr(e, false);
                    self.check_escaping_return(e);
                }
            }
            StmtKind::BreakVal(opt_expr) => {
                if let Some(e) = opt_expr {
                    self.check_expr(e, false);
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

    fn check_escaping_return(&mut self, expr: &Expr) {
        let ty = self.expr_types
            .get(&expr.key())
            .cloned()
            .unwrap_or(Type::Unit);
        let origins = self.infer_expr_origins(expr);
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
                            Some(decl_span),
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
                            Some(decl_span),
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
                        let ptr_origins = self.infer_expr_origins(inner);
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
                    let ptr_origins = self.infer_expr_origins(base);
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
                if !info.borrows.iter().any(|b| b.kind == BorrowKind::Mut) {
                    info.borrows.push(ActiveBorrow {
                        kind: BorrowKind::Shared,
                        holder: Some(holder_name.to_string()),
                        span,
                    });
                }
            }
        }
    }

    /// Deterministic local origin inference for any expression without mutating checker state.
    fn infer_expr_origins(&self, expr: &Expr) -> BTreeSet<Origin> {
        match &expr.kind {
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
            ExprKind::Ident(name) => self
                .find_var(name)
                .map(|(_, info)| info.origins.clone())
                .unwrap_or_default(),
            ExprKind::Cast { expr: inner, .. } | ExprKind::Move(inner) => {
                self.infer_expr_origins(inner)
            }
            ExprKind::StructLit { fields, .. } => {
                let mut out = BTreeSet::new();
                for (_, fe) in fields {
                    out.extend(self.infer_expr_origins(fe));
                }
                out
            }
            ExprKind::ArrayLit(elems) | ExprKind::Tuple(elems) => {
                let mut out = BTreeSet::new();
                for e in elems {
                    out.extend(self.infer_expr_origins(e));
                }
                out
            }
            ExprKind::ArrayRepeat { value, .. } => self.infer_expr_origins(value),
            ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => {
                let expr_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                if self.type_contains_ref(&expr_ty) {
                    self.infer_expr_origins(base)
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::BlockExpr(block) | ExprKind::UnsafeBlock(block) => block
                .tail_expr
                .as_ref()
                .map(|tail| self.infer_expr_origins(tail))
                .unwrap_or_default(),
            ExprKind::IfExpr {
                then_block,
                else_branch,
                ..
            } => {
                let mut out = then_block
                    .tail_expr
                    .as_ref()
                    .map(|tail| self.infer_expr_origins(tail))
                    .unwrap_or_default();
                if let Some(eb) = else_branch {
                    out.extend(self.infer_expr_origins(eb));
                }
                out
            }
            ExprKind::Call { callee, args, .. } => {
                let mut out = BTreeSet::new();
                if let Some(sig) = self.typed.functions.get(callee) {
                    if self.type_contains_ref(&sig.return_type) {
                        for (idx, (_, _, param_ty)) in sig.params.iter().enumerate() {
                            if self.type_contains_ref(param_ty) {
                                if let Some(arg) = args.get(idx) {
                                    out.extend(self.infer_expr_origins(arg));
                                }
                            }
                        }
                    }
                }
                out
            }
            _ => BTreeSet::new(),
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
                        if let PlaceOrigin::Owned { root, path } = self.classify_place(target) {
                            self.restore_assigned_place(&root, &path, target.span);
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
                if matches!(target.kind, ExprKind::FieldAccess { .. }) {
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
        match &expr.kind {
            ExprKind::Borrow {
                mutable,
                expr: inner,
            } => {
                let target_name = root_place_name(inner);
                if let Some(ref name) = target_name {
                    let origins = self.origins_for_place_borrow(name);
                    let path = self.owned_place_path(inner);
                    self.record_borrow(
                        name,
                        &path,
                        Some(inner),
                        if *mutable {
                            BorrowKind::Mut
                        } else {
                            BorrowKind::Shared
                        },
                        holder.map(|s| s.to_string()),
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
            ExprKind::Ident(name) => {
                let src_info = self
                    .find_var(name)
                    .map(|(_, info)| (info.origins.clone(), info.ty.clone()));
                self.check_expr(expr, false);

                if let Some((origins, ty)) = src_info {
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
                    origins
                } else {
                    BTreeSet::new()
                }
            }
            ExprKind::Call { callee, args, .. } => {
                self.check_call_with_holder(callee, args, holder)
            }
            ExprKind::StructLit { fields, .. } => {
                let mut all_origins = BTreeSet::new();
                for (_, fe) in fields {
                    let origins = self.check_expr_for_binding(fe, holder);
                    all_origins.extend(origins);
                }
                all_origins
            }
            ExprKind::ArrayLit(elems) | ExprKind::Tuple(elems) => {
                let mut all_origins = BTreeSet::new();
                for e in elems {
                    let origins = self.check_expr_for_binding(e, holder);
                    all_origins.extend(origins);
                }
                all_origins
            }
            ExprKind::ArrayRepeat { value, .. } => self.check_expr_for_binding(value, holder),
            ExprKind::FieldAccess { .. }
            | ExprKind::TupleIndex { .. }
            | ExprKind::Index { .. } => {
                let expr_ty = self
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let origins = self.infer_expr_origins(expr);
                self.check_expr(expr, false);
                if let Some(holder_name) = holder {
                    if self.type_contains_ref(&expr_ty) || !origins.is_empty() {
                        if !expr_ty.is_copy() {
                            if let Some(root) = root_place_name(expr) {
                                self.transfer_borrows_holder(&root, holder_name);
                            }
                        } else {
                            self.register_shared_borrows_for_origins(
                                &origins,
                                holder_name,
                                expr.span,
                            );
                        }
                    }
                }
                origins
            }
            _ => {
                self.check_expr(expr, false);
                BTreeSet::new()
            }
        }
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
                    let origins = self.infer_expr_origins(arg);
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
                    self.check_expr(arg, false);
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
                let origins = self.infer_expr_origins(arg);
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
                self.check_expr(arg, false);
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
                let origins = self.infer_expr_origins(val_arg);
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
                self.check_expr(val_arg, false);
            }
            return BTreeSet::new();
        }
        let sig = self.typed.functions.get(callee).cloned();
        let returns_ref = sig
            .as_ref()
            .map(|s| self.type_contains_ref(&s.return_type))
            .unwrap_or(false);
        let reborrow_first = matches!(callee, "simd_store" | "simd_store_masked");

        let mut temp_holders: Vec<(String, bool)> = Vec::new();
        let mut returned_origins = BTreeSet::new();

        for (idx, arg) in args.iter().enumerate() {
            let param_is_ref = sig
                .as_ref()
                .and_then(|s| s.params.get(idx))
                .map(|(_, _, t)| self.type_contains_ref(t))
                .unwrap_or(false);
            let contributes_to_return = returns_ref && param_is_ref;

            let param_mode = self
                .param_modes
                .and_then(|pm| pm.get(callee))
                .and_then(|modes| modes.get(idx).copied())
                .unwrap_or(ParamMode::Borrow);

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
                self.check_expr(inner, false);
            } else if self.uses_normative_modes
                && param_mode == ParamMode::Borrow
                && !param_is_ref
                && root_place_name(arg).is_some()
            {
                if let Some(name) = root_place_name(arg) {
                    let h = format!("__call_borrow_{}", arg.id);
                    let path = self.owned_place_path(arg);
                    self.record_borrow(
                        &name,
                        &path,
                        None,
                        BorrowKind::Shared,
                        Some(h.clone()),
                        arg.span,
                    );
                    temp_holders.push((h, contributes_to_return));
                }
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
                if contributes_to_return {
                    let arg_origins = self.infer_expr_origins(arg);
                    returned_origins.extend(arg_origins.iter().cloned());
                    // If passing an existing view binding into a view-returning call and storing
                    // the result in `holder`, ensure the underlying origins stay borrowed by `holder`.
                    if let (Some(holder_name), ExprKind::Ident(arg_name)) = (holder, &arg.kind) {
                        let arg_ty = self
                            .find_var(arg_name)
                            .map(|(_, info)| info.ty.clone());
                        self.check_expr(arg, false);
                        match arg_ty {
                            Some(Type::Ref { mutable: true, .. }) => {
                                self.transfer_borrows_holder(arg_name, holder_name);
                            }
                            Some(Type::Ref { mutable: false, .. }) => {
                                self.register_shared_borrows_for_origins(
                                    &arg_origins,
                                    holder_name,
                                    arg.span,
                                );
                            }
                            Some(other) if self.type_contains_ref(&other) || !arg_origins.is_empty() => {
                                if !other.is_copy() {
                                    self.transfer_borrows_holder(arg_name, holder_name);
                                } else {
                                    self.register_shared_borrows_for_origins(
                                        &arg_origins,
                                        holder_name,
                                        arg.span,
                                    );
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                }
                self.check_expr(arg, false);
            }
        }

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
                        if let Some(b) = info.borrows.first() {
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
                    } else if let Some(b) =
                        info.borrows.iter().find(|b| b.kind == BorrowKind::Mut)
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

    fn record_borrow(
        &mut self,
        target: &str,
        path: &[PlaceProj],
        place: Option<&Expr>,
        kind: BorrowKind,
        holder: Option<String>,
        span: Span,
    ) {
        let mut_pointee_err = if kind == BorrowKind::Mut {
            place.and_then(|p| self.check_mut_borrow_pointee(p).err())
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
        }
        if let Some(e) = err {
            self.errors.push(e);
        }
    }

    /// `in_place_ctx`: true when reading through a deref/field/index without moving the base.
    fn check_expr(&mut self, expr: &Expr, in_place_ctx: bool) {
        if self.expr_types
            .get(&expr.key())
            .map(|t| t.is_error())
            .unwrap_or(false)
        {
            return;
        }
        match &expr.kind {
            ExprKind::IntLit(_)
            | ExprKind::FloatLit(_)
            | ExprKind::BoolLit(_)
            | ExprKind::CharLit(_)
            | ExprKind::StringLit(_)
            | ExprKind::PathExpr(_)
            | ExprKind::UnitLit
            | ExprKind::Error => {}
            ExprKind::StringInterp { exprs, .. } => {
                for e in exprs {
                    self.check_expr(e, false);
                }
            }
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
            }
            ExprKind::Unary { expr: inner, .. }
            | ExprKind::Cast { expr: inner, .. } => {
                self.check_expr(inner, false);
            }
            ExprKind::Await(inner) => {
                self.check_expr(inner, false);
                self.check_await_suspension_safety(expr.span);
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.check_expr(lhs, false);
                self.check_expr(rhs, false);
            }
            ExprKind::Borrow {
                mutable,
                expr: inner,
            } => {
                if let Some(name) = root_place_name(inner) {
                    let temp_holder = format!("__tmp_borrow_{}", expr.id);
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
                        Some(temp_holder),
                        expr.span,
                    );
                } else {
                    self.check_expr(inner, false);
                }
            }
            ExprKind::Deref(inner) => {
                if !in_place_ctx {
                    let res_ty = self.expr_types
                        .get(&expr.key())
                        .cloned()
                        .unwrap_or(Type::Unit);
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
                            self.check_expr(inner, true);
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
                            self.check_expr(inner, true);
                        }
                        PlaceOrigin::Owned { root, path } => {
                            let use_span = if !is_move && matches!(inner.kind, ExprKind::Ident(_)) {
                                inner.span
                            } else {
                                expr.span
                            };
                            self.check_owned_place_access(&root, &path, is_move, use_span);
                        }
                        PlaceOrigin::Other => {
                            self.check_expr(inner, true);
                        }
                    }
                } else {
                    self.check_expr(inner, true);
                }
            }
            ExprKind::Call { callee, args, .. } => {
                self.check_call_with_holder(callee, args, None);
            }
            ExprKind::CallExpr { callee, args } => {
                self.check_expr(callee, false);
                for arg in args {
                    self.check_expr(arg, true);
                }
            }
            ExprKind::EnumVariant { fields, .. } => match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for e in es {
                        self.check_expr(e, true);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, v) in fs {
                        self.check_expr(v, true);
                    }
                }
            },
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
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, e) in fields {
                    self.check_expr(e, false);
                }
            }
            ExprKind::FieldAccess { base, field } => {
                if !in_place_ctx {
                    let field_ty = self.expr_types
                        .get(&expr.key())
                        .cloned()
                        .unwrap_or(Type::Unit);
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
                            self.check_expr(base, true);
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
                            self.check_expr(base, true);
                        }
                        PlaceOrigin::Owned { root, path } => {
                            self.check_owned_place_access(&root, &path, is_move, expr.span);
                        }
                        PlaceOrigin::Other => {
                            self.check_expr(base, true);
                        }
                    }
                } else {
                    self.check_expr(base, true);
                }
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
                if !in_place_ctx {
                    let elem_ty = self
                        .expr_types
                        .get(&expr.key())
                        .cloned()
                        .unwrap_or(Type::Unit);
                    if !elem_ty.is_copy() {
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
                }
                self.check_expr(base, true);
                self.check_expr(index, false);
            }
            ExprKind::UnsafeBlock(block) | ExprKind::BlockExpr(block) => {
                self.check_block(block, false);
            }
            ExprKind::Move(inner) => {
                self.check_expr(inner, false);
            }
            ExprKind::MutArg(inner) => {
                self.check_expr(inner, true);
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                let consumes = method == "into_iter";
                self.check_expr(receiver, !consumes);
                for a in args {
                    self.check_expr(a, false);
                }
            }
            ExprKind::PathCall { args, .. } => {
                for a in args {
                    self.check_expr(a, false);
                }
            }
            ExprKind::Tuple(elems) => {
                for e in elems {
                    self.check_expr(e, false);
                }
            }
            ExprKind::TupleIndex { base, .. } => {
                self.check_expr(base, true);
            }
            ExprKind::Range { start, end, .. } => {
                self.check_expr(start, false);
                self.check_expr(end, false);
            }
            ExprKind::Closure { params, body } => {
                self.scopes.push(HashMap::new());
                let scope_depth = self.scopes.len() - 1;
                for (pname, _) in params {
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(
                            pname.clone(),
                            VarInfo {
                                mutable: false,
                                ty: Type::Unit,
                                state: VarState::Initialized,
                                moved_paths: BTreeMap::new(),
                                borrows: Vec::new(),
                                origins: BTreeSet::new(),
                                scope_depth,
                                is_local: true,
                                is_arena: false,
                                decl_span: expr.span,
                            },
                        );
                    }
                }
                self.check_expr(body, false);
                self.scopes.pop();
            }
            ExprKind::Match { scrutinee, arms } => {
                let scrut_ty = self
                    .expr_types
                    .get(&scrutinee.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                self.check_expr(scrutinee, true);
                let saved = self.scopes.clone();
                let mut merged: Option<Vec<HashMap<String, VarInfo>>> = None;
                for arm in arms {
                    self.scopes = saved.clone();
                    self.scopes.push(HashMap::new());
                    self.bind_pattern_vars(&arm.pat, &scrut_ty, arm.pat.span);
                    if let Some(g) = &arm.guard {
                        self.check_expr(g, false);
                    }
                    self.check_expr(&arm.body, false);
                    self.scopes.pop();
                    merged = Some(match merged {
                        None => self.scopes.clone(),
                        Some(prev) => merge_branch_states(prev, self.scopes.clone()),
                    });
                }
                if let Some(m) = merged {
                    self.scopes = m;
                }
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                self.check_expr(cond, false);
                let saved = self.scopes.clone();
                self.check_block(then_block, false);
                let after_then = self.scopes.clone();
                if let Some(eb) = else_branch {
                    self.scopes = saved;
                    self.check_expr(eb, false);
                    let after_else = self.scopes.clone();
                    self.scopes = merge_branch_states(after_then, after_else);
                } else {
                    self.scopes = merge_branch_states(after_then, saved);
                }
            }
            ExprKind::LoopExpr(body) => {
                let saved = self.scopes.clone();
                self.check_block(body, false);
                let after = self.scopes.clone();
                self.scopes = merge_branch_states(after, saved);
            }
            ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            } => {
                let saved = self.scopes.clone();
                self.check_block(try_block, false);
                let after_try = self.scopes.clone();
                self.scopes = saved;
                self.scopes.push(HashMap::new());
                self.bind_pattern_vars(catch_pat, &Type::Unit, catch_pat.span);
                self.check_block(catch_block, false);
                self.scopes.pop();
                let after_catch = self.scopes.clone();
                self.scopes = merge_branch_states(after_try, after_catch);
            }
            ExprKind::Provide { bindings, body } => {
                let depth = self.provide_depth;
                self.provide_depth += 1;
                let mut holders = Vec::new();
                for (idx, (_, be)) in bindings.iter().enumerate() {
                    let holder = format!("__provide_handler_{}_{}", depth, idx);
                    self.check_expr_for_binding(be, Some(&holder));
                    holders.push(holder);
                }
                self.check_block(body, false);
                self.provide_depth = depth;
                for holder in holders {
                    self.release_borrows_held_by(&holder);
                }
            }
            ExprKind::TryOp(inner) => {
                self.check_expr(inner, false);
            }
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
        ExprKind::Index { base, .. } => root_place_name(base),
        ExprKind::Deref(inner) => root_place_name(inner),
        _ => None,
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
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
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
            StmtKind::Scope { body } => {
                if block_diverges(body) {
                    return true;
                }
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
            expr_types,
            pattern_binding_types,
            method_resolutions: HashMap::new(),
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
}
