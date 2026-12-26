use std::collections::HashMap;
use std::fmt;

use ichor_ast::*;
use ichor_span::{
    format_suggestion_note, suggest_near_names, Diagnostic, DiagnosticFix, FixApplicability, Span,
};

pub mod concurrency;
pub mod lower;
mod eco_builtins;
pub use concurrency::{
    build_trait_violation_diagnostic, check_type_send, check_type_sync, TraitImplInfo,
    TraitViolation,
};
pub use lower::{lower_high_level_program, mangle_type_expr, program_needs_lowering};

const PRIMITIVE_TYPE_NAMES: &[&str] = &[
    "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "f32", "f64", "bool", "str",
];

const COMMON_BUILTIN_NAMES: &[&str] = &[
    "println_i64",
    "print_i64",
    "println_u64",
    "println_f64",
    "println_bool",
    "println_str",
    "print_str",
    "str_len",
    "str_eq",
    "box_new",
    "assert",
    "abs_i64",
    "min_i64",
    "max_i64",
    "sqrt_f64",
    "simd_splat",
    "simd_from_array",
    "simd_to_array",
    "simd_extract",
    "simd_insert",
    "simd_fma",
    "simd_select",
    "simd_reduce_add",
    "simd_reduce_mul",
    "simd_reduce_min",
    "simd_reduce_max",
    "simd_shuffle",
    "simd_swizzle",
    "simd_load",
    "simd_store",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Bool,
    Str,
    Unit,
    Struct(String),
    Enum(String),
    Ref { mutable: bool, inner: Box<Type> },
    RawPtr { mutable: bool, inner: Box<Type> },
    Box(Box<Type>),
    Array { elem: Box<Type>, len: usize },
    Simd { elem: Box<Type>, lanes: usize },
    FnPtr { params: Vec<Type>, ret: Box<Type> },
    /// Poisoned type produced from error nodes or unresolved names to suppress cascading errors.
    Error,
}

impl Type {
    pub fn is_copy(&self) -> bool {
        match self {
            Type::I8
            | Type::U8
            | Type::I16
            | Type::U16
            | Type::I32
            | Type::U32
            | Type::I64
            | Type::U64
            | Type::F32
            | Type::F64
            | Type::Bool
            | Type::Str
            | Type::Unit
            | Type::Simd { .. }
            | Type::RawPtr { .. }
            | Type::FnPtr { .. }
            | Type::Error => true,
            Type::Ref { mutable: false, .. } => true,
            Type::Array { elem, .. } => elem.is_copy(),
            Type::Box(_) | Type::Struct(_) | Type::Enum(_) | Type::Ref { mutable: true, .. } => false,
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            Type::I8
                | Type::U8
                | Type::I16
                | Type::U16
                | Type::I32
                | Type::U32
                | Type::I64
                | Type::U64
        )
    }

    pub fn is_unsigned(&self) -> bool {
        matches!(self, Type::U8 | Type::U16 | Type::U32 | Type::U64)
    }

    pub fn is_signed_int(&self) -> bool {
        matches!(self, Type::I8 | Type::I16 | Type::I32 | Type::I64)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Type::F32 | Type::F64)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Type::Error)
    }

    pub fn is_simd_lane(&self) -> bool {
        self.is_numeric() || *self == Type::Bool
    }

    pub fn simd_parts(&self) -> Option<(&Type, usize)> {
        match self {
            Type::Simd { elem, lanes } => Some((elem.as_ref(), *lanes)),
            _ => None,
        }
    }

    pub fn is_lock_guard_struct(name: &str) -> bool {
        matches!(name, "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard")
    }

    pub fn needs_drop(&self, structs: &HashMap<String, StructInfo>) -> bool {
        let mut visited = std::collections::HashSet::new();
        self.needs_drop_inner(structs, &mut visited)
    }

    fn needs_drop_inner(
        &self,
        structs: &HashMap<String, StructInfo>,
        visited: &mut std::collections::HashSet<String>,
    ) -> bool {
        match self {
            Type::Box(_) => true,
            Type::Struct(name) => {
                // Async frames manage their own local drops inside `__poll_<fn>`.
                if name.starts_with("__AsyncFrame_") {
                    return false;
                }
                if Self::is_lock_guard_struct(name) {
                    return true;
                }
                if !visited.insert(name.clone()) {
                    return false;
                }
                structs
                    .get(name)
                    .map(|s| s.fields.iter().any(|(_, ty)| ty.needs_drop_inner(structs, visited)))
                    .unwrap_or(false)
            }
            Type::Array { elem, .. } => elem.needs_drop_inner(structs, visited),
            _ => false,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::I8 => write!(f, "i8"),
            Type::U8 => write!(f, "u8"),
            Type::I16 => write!(f, "i16"),
            Type::U16 => write!(f, "u16"),
            Type::I32 => write!(f, "i32"),
            Type::U32 => write!(f, "u32"),
            Type::I64 => write!(f, "i64"),
            Type::U64 => write!(f, "u64"),
            Type::F32 => write!(f, "f32"),
            Type::F64 => write!(f, "f64"),
            Type::Bool => write!(f, "bool"),
            Type::Str => write!(f, "str"),
            Type::Unit => write!(f, "()"),
            Type::Struct(s) => write!(f, "{}", s),
            Type::Enum(e) => write!(f, "{}", e),
            Type::Ref { mutable: false, inner } => write!(f, "&{}", inner),
            Type::Ref { mutable: true, inner } => write!(f, "&mut {}", inner),
            Type::RawPtr { mutable: false, inner } => write!(f, "*const {}", inner),
            Type::RawPtr { mutable: true, inner } => write!(f, "*mut {}", inner),
            Type::Box(inner) => write!(f, "Box<{}>", inner),
            Type::Array { elem, len } => write!(f, "[{}; {}]", elem, len),
            Type::Simd { elem, lanes } => write!(f, "Simd<{}, {}>", elem, lanes),
            Type::FnPtr { params, ret } => {
                write!(f, "fn(")?;
                for (i, p) in params.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}", p)?;
                }
                write!(f, ") -> {}", ret)
            }
            Type::Error => write!(f, "<error>"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StructInfo {
    pub name: String,
    pub attrs: StructAttrs,
    pub fields: Vec<(String, Type)>,
    pub field_spans: HashMap<String, Span>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct StaticInfo {
    pub name: String,
    pub mutable: bool,
    pub ty: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub name: String,
    pub is_unsafe: bool,
    pub is_extern: bool,
    pub extern_abi: Option<String>,
    pub is_async: bool,
    pub params: Vec<(String, bool, Type)>,
    pub return_type: Type,
    pub multiversion: Option<Vec<String>>,
    pub fast_math: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariantInfo {
    pub name: String,
    pub tag: i64,
    pub fields: Vec<(String, Type)>,
    pub is_struct_variant: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub name: String,
    pub variants: Vec<EnumVariantInfo>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedProgram {
    pub structs: HashMap<String, StructInfo>,
    pub enums: HashMap<String, EnumInfo>,
    pub functions: HashMap<String, FnSig>,
    pub statics: HashMap<String, StaticInfo>,
    pub trait_impls: HashMap<(String, MarkerTrait), TraitImplInfo>,
    pub expr_types: HashMap<usize, Type>,
    /// Resolved method calls (`expr.id -> (mangled_fn_name, autoref_mode)` where `None` = by value,
    /// `Some(false)` = `&receiver`, `Some(true)` = `&mut receiver`).
    pub method_resolutions: HashMap<usize, (String, Option<bool>)>,
    /// Lowered concrete program if high-level desugaring/monomorphization ran.
    pub lowered_program: Option<Program>,
}

/// Returns `true` if `name` is one of the built-in portable SIMD intrinsics.
pub fn is_simd_builtin(name: &str) -> bool {
    matches!(
        name,
        "simd_splat"
            | "simd_from_array"
            | "simd_to_array"
            | "simd_extract"
            | "simd_insert"
            | "simd_fma"
            | "simd_eq"
            | "simd_ne"
            | "simd_lt"
            | "simd_le"
            | "simd_gt"
            | "simd_ge"
            | "simd_select"
            | "simd_any"
            | "simd_all"
            | "simd_bitmask"
            | "simd_reduce_add"
            | "simd_reduce_mul"
            | "simd_reduce_min"
            | "simd_reduce_max"
            | "simd_reduce_and"
            | "simd_reduce_or"
            | "simd_reduce_xor"
            | "simd_shuffle"
            | "simd_swizzle"
            | "simd_load"
            | "simd_store"
            | "simd_load_masked"
            | "simd_store_masked"
    )
}

/// Resolves a parsed `TypeExpr` against a map of known struct definitions.
pub fn resolve_type_expr(
    ty: &TypeExpr,
    structs: &HashMap<String, StructInfo>,
) -> Result<Type, Diagnostic> {
    resolve_type(ty, structs)
}

/// Checks a single function body against a pre-resolved symbol table, returning
/// per-expression types and any diagnostics emitted for that function.
pub fn check_single_fn(
    fn_def: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
) -> (HashMap<usize, Type>, Vec<Diagnostic>) {
    let empty_enums = HashMap::new();
    let mut checker = FnChecker::new(
        structs,
        &empty_enums,
        functions,
        statics,
        trait_impls,
        &fn_def.name,
        fn_def.is_unsafe,
    );
    checker.check_fn(fn_def);
    (checker.expr_types, checker.errors)
}

/// Checks a single `static` initializer expression against a pre-resolved symbol table.
pub fn check_single_static(
    st: &StaticDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
) -> (HashMap<usize, Type>, Vec<Diagnostic>) {
    let Some(info) = statics.get(&st.name) else {
        return (HashMap::new(), Vec::new());
    };
    let empty_enums = HashMap::new();
    let mut checker = FnChecker::new(
        structs,
        &empty_enums,
        functions,
        statics,
        trait_impls,
        "",
        false,
    );
    if !info.ty.is_error() {
        if let Err(violation) = check_type_sync(&info.ty, structs, trait_impls) {
            checker.errors.push(build_trait_violation_diagnostic(
                &format!("static {}", st.name),
                &info.ty,
                &violation,
                st.span,
            ));
        }
    }
    let init_ty = checker.check_expr(&st.init, Some(&info.ty));
    if init_ty != info.ty && !init_ty.is_error() && !info.ty.is_error() {
        checker.errors.push(Diagnostic::error(
            "E0205",
            format!(
                "type mismatch in `static {}`: expected `{}`, found `{}`",
                st.name, info.ty, init_ty
            ),
            st.init.span,
        ));
    }
    (checker.expr_types, checker.errors)
}

/// Deterministically detects direct or mutual by-value struct type cycles (infinite-size types).
/// Indirection via `Box<T>`, `&T`, `&mut T`, `*const T`, or `*mut T` breaks the cycle.
pub fn check_struct_type_cycles(structs: &HashMap<String, StructInfo>) -> Vec<Diagnostic> {
    fn collect_direct_struct_deps(ty: &Type, out: &mut Vec<String>) {
        match ty {
            Type::Struct(name) => out.push(name.clone()),
            Type::Array { elem, len } if *len > 0 => collect_direct_struct_deps(elem, out),
            // Indirection (`Box<T>`, `&T`, `*const T`, `*mut T`) has fixed pointer size.
            _ => {}
        }
    }

    fn dfs(
        name: &str,
        structs: &HashMap<String, StructInfo>,
        state: &mut HashMap<String, u8>,
        stack: &mut Vec<String>,
        reported: &mut std::collections::BTreeSet<String>,
        errors: &mut Vec<Diagnostic>,
    ) {
        state.insert(name.to_string(), 1); // visiting
        stack.push(name.to_string());

        if let Some(info) = structs.get(name) {
            let mut deps = Vec::new();
            for (_, fty) in &info.fields {
                collect_direct_struct_deps(fty, &mut deps);
            }
            for dep in deps {
                if !structs.contains_key(&dep) {
                    continue;
                }
                match state.get(&dep).copied().unwrap_or(0) {
                    1 => {
                        if let Some(pos) = stack.iter().position(|s| s == &dep) {
                            let mut cycle: Vec<String> = stack[pos..].to_vec();
                            cycle.push(dep.clone());
                            // Canonicalize cycle key by lexicographically smallest member
                            // so each cycle is reported deterministically once.
                            let min_member = cycle[..cycle.len() - 1]
                                .iter()
                                .min()
                                .cloned()
                                .unwrap_or_else(|| dep.clone());
                            if reported.insert(min_member.clone()) {
                                let span = structs
                                    .get(&min_member)
                                    .map(|s| s.span)
                                    .unwrap_or(info.span);
                                errors.push(
                                    Diagnostic::error(
                                        "E0243",
                                        format!(
                                            "circular type dependency detected: `{}` has infinite size",
                                            cycle.join(" -> ")
                                        ),
                                        span,
                                    )
                                    .with_note(
                                        "insert indirection (such as `Box<T>`) to break the recursive struct cycle",
                                        None,
                                    ),
                                );
                            }
                        }
                    }
                    0 => dfs(&dep, structs, state, stack, reported, errors),
                    _ => {}
                }
            }
        }

        stack.pop();
        state.insert(name.to_string(), 2); // visited
    }

    let mut names: Vec<&String> = structs.keys().collect();
    names.sort();

    let mut state: HashMap<String, u8> = HashMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut reported: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut errors = Vec::new();

    for name in names {
        if state.get(name).copied().unwrap_or(0) == 0 {
            dfs(name, structs, &mut state, &mut stack, &mut reported, &mut errors);
        }
    }
    errors
}

pub fn check_program(program: &Program) -> Result<TypedProgram, Vec<Diagnostic>> {
    let (typed, errors) = check_program_impl(program, None, true);
    if errors.is_empty() {
        Ok(typed)
    } else {
        Err(errors)
    }
}

/// Lossy type checking that always returns the best-effort `TypedProgram` alongside all diagnostics.
pub fn check_program_lossy(program: &Program) -> (TypedProgram, Vec<Diagnostic>) {
    check_program_impl(program, None, false)
}

/// Lossy type checking that resolves all item signatures/structs in `program`, but only checks
/// bodies and reports diagnostics for items where `item_mask[idx]` is `true`.
pub fn check_program_lossy_filtered(
    program: &Program,
    item_mask: &[bool],
) -> (TypedProgram, Vec<Diagnostic>) {
    check_program_impl(program, Some(item_mask), false)
}

fn check_program_impl(
    program: &Program,
    item_mask: Option<&[bool]>,
    stop_after_pass1_errors: bool,
) -> (TypedProgram, Vec<Diagnostic>) {
    let mut errors = Vec::new();

    // Run high-level desugaring/monomorphization pass (enums/generics/traits/impls/closures/inline mods)
    let lowered_program = if item_mask.is_none() && lower::program_needs_lowering(program) {
        let (lowered, lower_errs) = lower::lower_high_level_program(program);
        errors.extend(lower_errs);
        Some(lowered)
    } else {
        None
    };
    let program = lowered_program.as_ref().unwrap_or(program);

    let mut structs = HashMap::new();
    let mut enums: HashMap<String, EnumInfo> = HashMap::new();
    let mut functions = HashMap::new();
    let mut statics = HashMap::new();
    let mut trait_impls: HashMap<(String, MarkerTrait), TraitImplInfo> = HashMap::new();

    let should_report = |idx: usize| -> bool {
        item_mask
            .and_then(|m| m.get(idx).copied())
            .unwrap_or(true)
    };

    // Pass 1a: register struct and enum names so fields can reference other types
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Struct(s) = item {
            if structs.contains_key(&s.name) || enums.contains_key(&s.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0200",
                        format!("duplicate struct definition `{}`", s.name),
                        s.span,
                    ));
                }
            } else {
                structs.insert(
                    s.name.clone(),
                    StructInfo {
                        name: s.name.clone(),
                        attrs: s.attrs.clone(),
                        fields: Vec::new(),
                        field_spans: HashMap::new(),
                        span: s.span,
                    },
                );
            }
        } else if let Item::Enum(e) = item {
            if enums.contains_key(&e.name) || structs.contains_key(&e.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0200",
                        format!("duplicate enum definition `{}`", e.name),
                        e.span,
                    ));
                }
            } else {
                enums.insert(
                    e.name.clone(),
                    EnumInfo {
                        name: e.name.clone(),
                        variants: Vec::new(),
                        span: e.span,
                    },
                );
            }
        }
    }

    // Pass 1b: resolve struct and enum field types
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Struct(s) = item {
            let mut resolved_fields = Vec::new();
            let mut field_spans = HashMap::new();
            for field in &s.fields {
                field_spans.insert(field.name.clone(), field.span);
                match resolve_type_with_enums(&field.ty, &structs, &enums) {
                    Ok(ty) => resolved_fields.push((field.name.clone(), ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            if let Some(info) = structs.get_mut(&s.name) {
                info.fields = resolved_fields;
                info.field_spans = field_spans;
            }
        } else if let Item::Enum(e) = item {
            let mut resolved_variants = Vec::new();
            for (tag_idx, variant) in e.variants.iter().enumerate() {
                let mut fields = Vec::new();
                let is_struct_variant = matches!(variant.fields, EnumVariantFields::Struct(_));
                match &variant.fields {
                    EnumVariantFields::Unit => {}
                    EnumVariantFields::Tuple(tys) => {
                        for (fi, ty_expr) in tys.iter().enumerate() {
                            match resolve_type_with_enums(ty_expr, &structs, &enums) {
                                Ok(ty) => fields.push((format!("_{}", fi), ty)),
                                Err(err) => {
                                    if should_report(idx) {
                                        errors.push(err);
                                    }
                                }
                            }
                        }
                    }
                    EnumVariantFields::Struct(sfields) => {
                        for f in sfields {
                            match resolve_type_with_enums(&f.ty, &structs, &enums) {
                                Ok(ty) => fields.push((f.name.clone(), ty)),
                                Err(err) => {
                                    if should_report(idx) {
                                        errors.push(err);
                                    }
                                }
                            }
                        }
                    }
                }
                resolved_variants.push(EnumVariantInfo {
                    name: variant.name.clone(),
                    tag: tag_idx as i64,
                    fields,
                    is_struct_variant,
                    span: variant.span,
                });
            }
            if let Some(info) = enums.get_mut(&e.name) {
                info.variants = resolved_variants;
            }
        }
    }

    // Pass 1b.5: validate struct layout attributes (@layout(SoA), @repr(C), @align(N))
    for item in &program.items {
        if let Item::Struct(s) = item {
            if let Some(align) = s.attrs.align {
                if align == 0 || (align & (align - 1)) != 0 {
                    errors.push(Diagnostic::error(
                        "E0242",
                        format!(
                            "`@align({})` on struct `{}` requires a positive power-of-two alignment",
                            align, s.name
                        ),
                        s.span,
                    ));
                }
            }
            if s.attrs.layout_soa {
                if s.attrs.repr == ReprKind::C || s.attrs.repr == ReprKind::Packed {
                    errors.push(Diagnostic::error(
                        "E0240",
                        format!(
                            "struct `{}` cannot combine `@layout(SoA)` with `@repr({})`",
                            s.name,
                            if s.attrs.repr == ReprKind::C { "C" } else { "packed" }
                        ),
                        s.span,
                    ));
                }
                if let Some(info) = structs.get(&s.name) {
                    for (fname, fty) in &info.fields {
                        if type_violates_soa(&s.name, fty, &structs, &mut std::collections::HashSet::new()) {
                            errors.push(Diagnostic::error(
                                "E0241",
                                format!(
                                    "`@layout(SoA)` struct `{}` cannot contain reference or self-referential field `{}: {}`",
                                    s.name, fname, fty
                                ),
                                s.span,
                            ));
                        }
                    }
                }
            }
        }
    }

    // Pass 1b.6: detect direct/mutual by-value circular struct type dependencies
    if item_mask.is_none() {
        errors.extend(check_struct_type_cycles(&structs));
    }

    // Pass 1c: resolve function signatures
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Function(f) = item {
            if functions.contains_key(&f.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0201",
                        format!("duplicate function definition `{}`", f.name),
                        f.span,
                    ));
                }
                continue;
            }
            let mut params = Vec::new();
            for p in &f.params {
                match resolve_type_with_enums(&p.ty, &structs, &enums) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            let return_type = match &f.return_type {
                Some(rt) => match resolve_type_with_enums(rt, &structs, &enums) {
                    Ok(ty) => ty,
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                        Type::Unit
                    }
                },
                None => Type::Unit,
            };
            let mut multiversion: Option<Vec<String>> = None;
            let mut fast_math = false;
            let mut has_test_attr = false;
            let mut should_panic_span: Option<Span> = None;
            let mut ignore_span: Option<Span> = None;
            for attr in &f.attrs {
                match attr.name.as_str() {
                    "multiversion" => {
                        if attr.args.is_empty() {
                            multiversion = Some(vec![
                                "avx2".to_string(),
                                "sse4_2".to_string(),
                                "baseline".to_string(),
                            ]);
                        } else {
                            let mut targets = Vec::new();
                            for arg in &attr.args {
                                match arg.as_str() {
                                    "avx2" | "avx" | "sse4_2" | "fma" | "bmi1" | "bmi2"
                                    | "baseline" => targets.push(arg.clone()),
                                    other => errors.push(Diagnostic::error(
                                        "E0234",
                                        format!(
                                            "unsupported multiversion target `{}` (expected avx2, avx, sse4_2, fma, bmi1, bmi2, or baseline)",
                                            other
                                        ),
                                        attr.span,
                                    )),
                                }
                            }
                            if !targets.iter().any(|t| t == "baseline") {
                                targets.push("baseline".to_string());
                            }
                            multiversion = Some(targets);
                        }
                    }
                    "fast_math" => {
                        fast_math = true;
                    }
                    "test" => {
                        has_test_attr = true;
                        if !attr.args.is_empty() && should_report(idx) {
                            errors.push(Diagnostic::error(
                                "E0237",
                                "`#[test]` attribute does not accept arguments",
                                attr.span,
                            ));
                        }
                    }
                    "should_panic" => {
                        should_panic_span = Some(attr.span);
                    }
                    "ignore" => {
                        ignore_span = Some(attr.span);
                    }
                    "cfg" => {
                        // Allow `#[cfg(test)]` for test-only helper functions.
                        if attr.args.len() != 1 || attr.args[0] != "test" {
                            if should_report(idx) {
                                errors.push(Diagnostic::error(
                                    "E0237",
                                    "only `#[cfg(test)]` is supported in `#[cfg(...)]`",
                                    attr.span,
                                ));
                            }
                        }
                    }
                    other => {
                        errors.push(Diagnostic::error(
                            "E0235",
                            format!("unknown function attribute `#[{}]`", other),
                            attr.span,
                        ));
                    }
                }
            }
            if has_test_attr && should_report(idx) {
                if !params.is_empty() {
                    errors.push(Diagnostic::error(
                        "E0236",
                        format!(
                            "`#[test]` function `{}` must take zero arguments (found {})",
                            f.name,
                            params.len()
                        ),
                        f.span,
                    ));
                }
                if !matches!(return_type, Type::Unit | Type::I64) {
                    errors.push(Diagnostic::error(
                        "E0236",
                        format!(
                            "`#[test]` function `{}` must return `()` or `i64` (found `{}`)",
                            f.name, return_type
                        ),
                        f.span,
                    ));
                }
            } else if should_report(idx) {
                if let Some(sp) = should_panic_span {
                    errors.push(Diagnostic::error(
                        "E0237",
                        format!(
                            "`#[should_panic]` on `{}` requires `#[test]`",
                            f.name
                        ),
                        sp,
                    ));
                }
                if let Some(sp) = ignore_span {
                    errors.push(Diagnostic::error(
                        "E0237",
                        format!(
                            // SAFETY-REVIEW: diagnostic message referencing the Ichor attribute, not a skipped Rust test
                            "`#[ignore]` on `{}` requires `#[test]`",
                            f.name
                        ),
                        sp,
                    ));
                }
            }
            functions.insert(
                f.name.clone(),
                FnSig {
                    name: f.name.clone(),
                    is_unsafe: f.is_unsafe,
                    is_extern: false,
                    extern_abi: None,
                    is_async: f.is_async,
                    params,
                    return_type,
                    multiversion,
                    fast_math,
                    span: f.span,
                },
            );
        } else if let Item::ExternFn(ef) = item {
            if functions.contains_key(&ef.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0201",
                        format!("duplicate function definition `{}`", ef.name),
                        ef.span,
                    ));
                }
                continue;
            }
            let mut params = Vec::new();
            for p in &ef.params {
                match resolve_type_with_enums(&p.ty, &structs, &enums) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            let return_type = match &ef.return_type {
                Some(rt) => match resolve_type_with_enums(rt, &structs, &enums) {
                    Ok(ty) => ty,
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                        Type::Unit
                    }
                },
                None => Type::Unit,
            };
            functions.insert(
                ef.name.clone(),
                FnSig {
                    name: ef.name.clone(),
                    is_unsafe: true,
                    is_extern: true,
                    extern_abi: Some(ef.abi.clone()),
                    is_async: false,
                    params,
                    return_type,
                    multiversion: None,
                    fast_math: false,
                    span: ef.span,
                },
            );
        } else if let Item::Static(st) = item {
            if statics.contains_key(&st.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0201",
                        format!("duplicate static definition `{}`", st.name),
                        st.span,
                    ));
                }
                continue;
            }
            let ty = match resolve_type_with_enums(&st.ty, &structs, &enums) {
                Ok(t) => t,
                Err(e) => {
                    if should_report(idx) {
                        errors.push(e);
                    }
                    Type::I64
                }
            };
            statics.insert(
                st.name.clone(),
                StaticInfo {
                    name: st.name.clone(),
                    mutable: st.mutable,
                    ty,
                    span: st.span,
                },
            );
        } else if let Item::TraitImpl(ti) = item {
            if !structs.contains_key(&ti.target_type) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0202",
                        format!(
                            "cannot implement `{}` for unknown struct `{}`",
                            ti.trait_kind, ti.target_type
                        ),
                        ti.span,
                    ));
                }
                continue;
            }
            if !ti.is_negative && !ti.is_unsafe {
                if should_report(idx) {
                    errors.push(
                        Diagnostic::error(
                            "E0605",
                            format!(
                                "manual implementation of `{}` for `{}` is forbidden in safe code; requires `unsafe impl {} for {} {{}}`",
                                ti.trait_kind, ti.target_type, ti.trait_kind, ti.target_type
                            ),
                            ti.span,
                        )
                        .with_primary_label(format!(
                            "safe `impl {}` is not allowed",
                            ti.trait_kind
                        ))
                        .with_note(
                            "Send and Sync are auto-derived; manual positive overrides require `unsafe impl` and an audited safety invariant",
                            None,
                        ),
                    );
                }
                continue;
            }
            let key = (ti.target_type.clone(), ti.trait_kind);
            if trait_impls.contains_key(&key) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0201",
                        format!(
                            "duplicate `{}` implementation for `{}`",
                            ti.trait_kind, ti.target_type
                        ),
                        ti.span,
                    ));
                }
            } else {
                trait_impls.insert(
                    key,
                    TraitImplInfo {
                        is_unsafe: ti.is_unsafe,
                        is_negative: ti.is_negative,
                        span: ti.span,
                    },
                );
            }
        }
    }

    if stop_after_pass1_errors && !errors.is_empty() {
        return (
            TypedProgram {
                structs,
                enums,
                functions,
                statics,
                trait_impls,
                expr_types: HashMap::new(),
                method_resolutions: HashMap::new(),
                lowered_program,
            },
            errors,
        );
    }

    // Pass 1.5: synthesize `__AsyncFrame_<name>` StructInfo for every `async fn`
    // (parameters, return type, local variables, and awaited sub-futures) before Pass 2
    // so `Send`/`Sync` checks on async futures inspect all captured types.
    let mut synthesized_frames: Vec<(String, StructInfo)> = Vec::new();
    for item in &program.items {
        if let Item::Function(f) = item {
            if !f.is_async {
                continue;
            }
            let Some(sig) = functions.get(&f.name) else {
                continue;
            };
            let mut collector = FnChecker::new(
                &structs,
                &enums,
                &functions,
                &statics,
                &trait_impls,
                &f.name,
                f.is_unsafe,
            );
            collector.check_concurrency_bounds = false;
            collector.async_frame_locals = Some(Vec::new());
            collector.check_fn(f);

            let frame_name = format!("__AsyncFrame_{}", f.name);
            let mut fields: Vec<(String, Type)> = Vec::new();
            let mut field_spans: HashMap<String, Span> = HashMap::new();
            let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();

            fields.push(("__state".to_string(), Type::I64));
            used_names.insert("__state".to_string());

            if sig.return_type != Type::Unit && !sig.return_type.is_error() {
                let rspan = f.return_type.as_ref().map(|t| t.span).unwrap_or(f.span);
                fields.push(("__result".to_string(), sig.return_type.clone()));
                field_spans.insert("__result".to_string(), rspan);
                used_names.insert("__result".to_string());
            }

            for (pidx, (pname, _, pty)) in sig.params.iter().enumerate() {
                if *pty == Type::Unit || pty.is_error() {
                    continue;
                }
                let fname = if used_names.insert(pname.clone()) {
                    pname.clone()
                } else {
                    let alt = format!("{}$param{}", pname, pidx);
                    used_names.insert(alt.clone());
                    alt
                };
                let pspan = f.params.get(pidx).map(|p| p.span).unwrap_or(f.span);
                fields.push((fname.clone(), pty.clone()));
                field_spans.insert(fname, pspan);
            }

            if let Some(captured) = collector.async_frame_locals {
                for (lidx, (lname, lty, lspan)) in captured.into_iter().enumerate() {
                    if lty == Type::Unit
                        || lty.is_error()
                        || matches!(&lty, Type::Struct(s) if s == "__YieldNow")
                    {
                        continue;
                    }
                    let fname = if used_names.insert(lname.clone()) {
                        lname
                    } else {
                        let alt = format!("{}${}", lname, lidx);
                        used_names.insert(alt.clone());
                        alt
                    };
                    fields.push((fname.clone(), lty));
                    field_spans.insert(fname, lspan);
                }
            }

            synthesized_frames.push((
                frame_name.clone(),
                StructInfo {
                    name: frame_name,
                    attrs: StructAttrs::default(),
                    fields,
                    field_spans,
                    span: f.span,
                },
            ));
        }
    }
    for (frame_name, sinfo) in synthesized_frames {
        structs.insert(frame_name, sinfo);
    }

    // Pass 2: check static initializers and function bodies (parallelized across threads for large programs)
    let mut expr_types = HashMap::new();
    let mut method_resolutions = HashMap::new();
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Static(st) = item {
            if should_report(idx) {
                if let Some(info) = statics.get(&st.name) {
                    let mut checker = FnChecker::new(
                        &structs,
                        &enums,
                        &functions,
                        &statics,
                        &trait_impls,
                        "",
                        false,
                    );
                    if !info.ty.is_error() {
                        if let Err(violation) = check_type_sync(&info.ty, &structs, &trait_impls) {
                            checker.errors.push(build_trait_violation_diagnostic(
                                &format!("static {}", st.name),
                                &info.ty,
                                &violation,
                                st.span,
                            ));
                        }
                    }
                    let init_ty = checker.check_expr(&st.init, Some(&info.ty));
                    if init_ty != info.ty {
                        checker.errors.push(Diagnostic::error(
                            "E0205",
                            format!(
                                "type mismatch in `static {}`: expected `{}`, found `{}`",
                                st.name, info.ty, init_ty
                            ),
                            st.init.span,
                        ));
                    }
                    expr_types.extend(checker.expr_types);
                    method_resolutions.extend(checker.method_resolutions);
                    errors.extend(checker.errors);
                }
            }
        }
    }

    let fns: Vec<&FnDef> = program
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, it)| match it {
            Item::Function(f) if should_report(idx) => Some(f),
            _ => None,
        })
        .collect();

    if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = (fns.len() + num_threads - 1) / num_threads;
        let results: Vec<(
            HashMap<usize, Type>,
            HashMap<usize, (String, Option<bool>)>,
            Vec<Diagnostic>,
        )> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                let structs_ref = &structs;
                let enums_ref = &enums;
                let funcs_ref = &functions;
                let statics_ref = &statics;
                let impls_ref = &trait_impls;
                handles.push(scope.spawn(move || {
                    let mut local_types = HashMap::new();
                    let mut local_methods = HashMap::new();
                    let mut local_errs = Vec::new();
                    for f in chunk {
                        let mut checker = FnChecker::new(
                            structs_ref,
                            enums_ref,
                            funcs_ref,
                            statics_ref,
                            impls_ref,
                            &f.name,
                            f.is_unsafe,
                        );
                        checker.check_fn(f);
                        local_types.extend(checker.expr_types);
                        local_methods.extend(checker.method_resolutions);
                        local_errs.extend(checker.errors);
                    }
                    (local_types, local_methods, local_errs)
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (lt, lm, le) in results {
            expr_types.extend(lt);
            method_resolutions.extend(lm);
            errors.extend(le);
        }
    } else {
        for f in fns {
            let mut checker = FnChecker::new(
                &structs,
                &enums,
                &functions,
                &statics,
                &trait_impls,
                &f.name,
                f.is_unsafe,
            );
            checker.check_fn(f);
            expr_types.extend(checker.expr_types);
            method_resolutions.extend(checker.method_resolutions);
            errors.extend(checker.errors);
        }
    }

    (
        TypedProgram {
            structs,
            enums,
            functions,
            statics,
            trait_impls,
            expr_types,
            method_resolutions,
            lowered_program,
        },
        errors,
    )
}

fn resolve_named_type(
    name: &str,
    structs: &HashMap<String, StructInfo>,
    span: Span,
) -> Result<Type, Diagnostic> {
    let empty_enums = HashMap::new();
    resolve_named_type_with_enums(name, structs, &empty_enums, span)
}

fn resolve_named_type_with_enums(
    name: &str,
    structs: &HashMap<String, StructInfo>,
    enums: &HashMap<String, EnumInfo>,
    span: Span,
) -> Result<Type, Diagnostic> {
    match name {
        "i8" => Ok(Type::I8),
        "u8" => Ok(Type::U8),
        "i16" => Ok(Type::I16),
        "u16" => Ok(Type::U16),
        "i32" => Ok(Type::I32),
        "u32" => Ok(Type::U32),
        "i64" => Ok(Type::I64),
        "u64" => Ok(Type::U64),
        "f32" => Ok(Type::F32),
        "f64" => Ok(Type::F64),
        "bool" => Ok(Type::Bool),
        "str" => Ok(Type::Str),
        other if structs.contains_key(other) => Ok(Type::Struct(other.to_string())),
        other if enums.contains_key(other) => Ok(Type::Enum(other.to_string())),
        other => {
            let candidates = PRIMITIVE_TYPE_NAMES
                .iter()
                .copied()
                .chain(structs.keys().map(|s| s.as_str()))
                .chain(enums.keys().map(|s| s.as_str()));
            let suggestions = suggest_near_names(other, candidates, 3);
            let mut diag = Diagnostic::error(
                "E0202",
                format!("unknown type `{}`", other),
                span,
            )
            .with_primary_label("not found in this scope");
            if let Some(note) = format_suggestion_note(&suggestions) {
                diag = diag.with_note(note, None);
            }
            if let Some(best) = suggestions.first() {
                diag = diag.with_fix(DiagnosticFix::new(
                    format!("replace with `{}`", best),
                    span,
                    best.clone(),
                    FixApplicability::MaybeIncorrect,
                ));
            }
            Err(diag)
        }
    }
}

/// Returns `true` if `ty` contains a reference (`&T` / `&mut T`) or a self-referential
/// cycle back to `root_struct` (directly or via `Box<T>` / nested structs), which is
/// prohibited in `@layout(SoA)` types.
fn type_violates_soa(
    root_struct: &str,
    ty: &Type,
    structs: &HashMap<String, StructInfo>,
    visited: &mut std::collections::HashSet<String>,
) -> bool {
    match ty {
        Type::Ref { .. } => true,
        Type::Box(inner) => type_violates_soa(root_struct, inner, structs, visited),
        Type::Array { elem, .. } => type_violates_soa(root_struct, elem, structs, visited),
        Type::Struct(name) => {
            if name == root_struct {
                return true;
            }
            if !visited.insert(name.clone()) {
                return false;
            }
            if let Some(info) = structs.get(name) {
                for (_, fty) in &info.fields {
                    if type_violates_soa(root_struct, fty, structs, visited) {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn resolve_type(ty: &TypeExpr, structs: &HashMap<String, StructInfo>) -> Result<Type, Diagnostic> {
    let empty_enums = HashMap::new();
    resolve_type_with_enums(ty, structs, &empty_enums)
}

fn resolve_type_with_enums(
    ty: &TypeExpr,
    structs: &HashMap<String, StructInfo>,
    enums: &HashMap<String, EnumInfo>,
) -> Result<Type, Diagnostic> {
    match &ty.kind {
        TypeExprKind::Unit => Ok(Type::Unit),
        TypeExprKind::Error => Ok(Type::Error),
        TypeExprKind::Named(name) => resolve_named_type_with_enums(name, structs, enums, ty.span),
        TypeExprKind::Generic { name, args } => {
            let mangled = format!(
                "{}__{}",
                name,
                args.iter()
                    .map(lower::mangle_type_expr)
                    .collect::<Vec<_>>()
                    .join("__")
            );
            resolve_named_type_with_enums(&mangled, structs, enums, ty.span)
        }
        TypeExprKind::FnPtr { params, ret } => {
            let mut resolved_params = Vec::with_capacity(params.len());
            for p in params {
                resolved_params.push(resolve_type_with_enums(p, structs, enums)?);
            }
            let resolved_ret = resolve_type_with_enums(ret, structs, enums)?;
            Ok(Type::FnPtr {
                params: resolved_params,
                ret: Box::new(resolved_ret),
            })
        }
        TypeExprKind::Ref { mutable, inner } => Ok(Type::Ref {
            mutable: *mutable,
            inner: Box::new(resolve_type_with_enums(inner, structs, enums)?),
        }),
        TypeExprKind::RawPtr { mutable, inner } => Ok(Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(resolve_type_with_enums(inner, structs, enums)?),
        }),
        TypeExprKind::Box(inner) => Ok(Type::Box(Box::new(resolve_type_with_enums(
            inner, structs, enums,
        )?))),
        TypeExprKind::Array { elem, len } => Ok(Type::Array {
            elem: Box::new(resolve_type_with_enums(elem, structs, enums)?),
            len: *len,
        }),
        TypeExprKind::Simd { elem, lanes } => {
            let elem_ty = resolve_type_with_enums(elem, structs, enums)?;
            if !elem_ty.is_simd_lane() {
                return Err(Diagnostic::error(
                    "E0230",
                    format!(
                        "unsupported SIMD lane type `{}` (expected integer, floating-point, or `bool`)",
                        elem_ty
                    ),
                    elem.span,
                ));
            }
            if !lanes.is_power_of_two() || *lanes < 2 || *lanes > 64 {
                return Err(Diagnostic::error(
                    "E0231",
                    format!(
                        "unsupported SIMD lane count `{}` (must be a power of two between 2 and 64)",
                        lanes
                    ),
                    ty.span,
                ));
            }
            Ok(Type::Simd {
                elem: Box::new(elem_ty),
                lanes: *lanes,
            })
        }
    }
}

struct FnChecker<'a> {
    structs: &'a HashMap<String, StructInfo>,
    enums: &'a HashMap<String, EnumInfo>,
    functions: &'a HashMap<String, FnSig>,
    statics: &'a HashMap<String, StaticInfo>,
    trait_impls: &'a HashMap<(String, MarkerTrait), TraitImplInfo>,
    expected_return: Type,
    in_async_fn: bool,
    return_type_span: Option<Span>,
    scopes: Vec<HashMap<String, Type>>,
    expr_types: HashMap<usize, Type>,
    method_resolutions: HashMap<usize, (String, Option<bool>)>,
    errors: Vec<Diagnostic>,
    loop_depth: usize,
    unsafe_depth: usize,
    scope_depth: usize,
    check_concurrency_bounds: bool,
    async_frame_locals: Option<Vec<(String, Type, Span)>>,
}

impl<'a> FnChecker<'a> {
    fn new(
        structs: &'a HashMap<String, StructInfo>,
        enums: &'a HashMap<String, EnumInfo>,
        functions: &'a HashMap<String, FnSig>,
        statics: &'a HashMap<String, StaticInfo>,
        trait_impls: &'a HashMap<(String, MarkerTrait), TraitImplInfo>,
        fn_name: &str,
        is_unsafe: bool,
    ) -> Self {
        let (expected_return, in_async_fn) = functions
            .get(fn_name)
            .map(|s| (s.return_type.clone(), s.is_async))
            .unwrap_or((Type::Unit, false));
        Self {
            structs,
            enums,
            functions,
            statics,
            trait_impls,
            expected_return,
            in_async_fn,
            return_type_span: None,
            scopes: vec![HashMap::new()],
            expr_types: HashMap::new(),
            method_resolutions: HashMap::new(),
            errors: Vec::new(),
            loop_depth: 0,
            unsafe_depth: if is_unsafe { 1 } else { 0 },
            scope_depth: 0,
            check_concurrency_bounds: true,
            async_frame_locals: None,
        }
    }

    fn lookup(&self, name: &str) -> Option<Type> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty.clone());
            }
        }
        None
    }

    fn insert(&mut self, name: String, ty: Type) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, ty);
        }
    }

    fn check_fn(&mut self, f: &FnDef) {
        self.return_type_span = f.return_type.as_ref().map(|t| t.span);
        if let Some(sig) = self.functions.get(&f.name) {
            for (name, _, ty) in &sig.params {
                self.insert(name.clone(), ty.clone());
            }
        }
        let body_ty = self.check_block(&f.body, Some(&self.expected_return.clone()));
        if self.expected_return != Type::Unit && !self.expected_return.is_error() {
            if let Some(tail) = &f.body.tail_expr {
                if !body_ty.is_error() && body_ty != self.expected_return {
                    let mut diag = Diagnostic::error(
                        "E0203",
                        format!(
                            "mismatched return type: expected `{}`, found `{}`",
                            self.expected_return, body_ty
                        ),
                        tail.span,
                    )
                    .with_primary_label(format!("expected `{}`, found `{}`", self.expected_return, body_ty));
                    if let Some(ret_span) = self.return_type_span {
                        diag = diag.with_secondary_span(
                            ret_span,
                            format!("expected `{}` because of return type", self.expected_return),
                        );
                    }
                    self.errors.push(diag);
                }
            } else if !block_always_returns(&f.body) && !block_has_error_stmt(&f.body) {
                self.errors.push(Diagnostic::error(
                    "E0204",
                    format!(
                        "function `{}` may exit without returning `{}`",
                        f.name, self.expected_return
                    ),
                    f.span,
                ));
            }
        }
    }

    fn check_block(&mut self, block: &Block, expected_tail: Option<&Type>) -> Type {
        self.scopes.push(HashMap::new());
        for stmt in &block.stmts {
            self.check_stmt(stmt);
        }
        let ty = if let Some(tail) = &block.tail_expr {
            self.check_expr(tail, expected_tail)
        } else {
            Type::Unit
        };
        self.scopes.pop();
        ty
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { name, ty, init, .. } => {
                let annotated = ty.as_ref().and_then(|t| match resolve_type_with_enums(t, self.structs, self.enums) {
                    Ok(rt) => Some((rt, t.span)),
                    Err(e) => {
                        self.errors.push(e);
                        Some((Type::Error, t.span))
                    }
                });
                let init_ty = self.check_expr(init, annotated.as_ref().map(|(t, _)| t));
                let final_ty = if let Some((ann, ann_span)) = annotated {
                    if !ann.is_error() && !init_ty.is_error() && ann != init_ty {
                        self.errors.push(
                            Diagnostic::error(
                                "E0205",
                                format!(
                                    "type mismatch in `let {}`: expected `{}`, found `{}`",
                                    name, ann, init_ty
                                ),
                                init.span,
                            )
                            .with_primary_label(format!("expected `{}`, found `{}`", ann, init_ty))
                            .with_secondary_span(ann_span, "expected due to this type annotation"),
                        );
                    }
                    ann
                } else {
                    init_ty
                };
                if let Some(ref mut captured) = self.async_frame_locals {
                    captured.push((name.clone(), final_ty.clone(), stmt.span));
                }
                self.insert(name.clone(), final_ty);
            }
            StmtKind::Assign { target, value } => {
                if let ExprKind::Ident(name) = &target.kind {
                    if self.lookup(name).is_none() {
                        if let Some(st) = self.statics.get(name) {
                            if !st.mutable {
                                self.errors.push(Diagnostic::error(
                                    "E0302",
                                    format!("cannot assign to immutable static `{}`", name),
                                    target.span,
                                ));
                            }
                        }
                    }
                }
                let target_ty = self.check_expr(target, None);
                let val_ty = self.check_expr(value, Some(&target_ty));
                if !target_ty.is_error() && !val_ty.is_error() && target_ty != val_ty {
                    self.errors.push(
                        Diagnostic::error(
                            "E0206",
                            format!(
                                "type mismatch in assignment: cannot assign `{}` to `{}`",
                                val_ty, target_ty
                            ),
                            value.span,
                        )
                        .with_primary_label(format!("expected `{}`, found `{}`", target_ty, val_ty))
                        .with_secondary_span(target.span, format!("target has type `{}`", target_ty)),
                    );
                }
            }
            StmtKind::Expr(e) => {
                self.check_expr(e, None);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                let cond_ty = self.check_expr(cond, Some(&Type::Bool));
                if !cond_ty.is_error() && cond_ty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0207",
                        format!("`if` condition must be `bool`, found `{}`", cond_ty),
                        cond.span,
                    ));
                }
                self.check_block(then_block, None);
                if let Some(eb) = else_block {
                    self.check_block(eb, None);
                }
            }
            StmtKind::While { cond, body } => {
                let cond_ty = self.check_expr(cond, Some(&Type::Bool));
                if !cond_ty.is_error() && cond_ty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0208",
                        format!("`while` condition must be `bool`, found `{}`", cond_ty),
                        cond.span,
                    ));
                }
                self.loop_depth += 1;
                self.check_block(body, None);
                self.loop_depth -= 1;
            }
            StmtKind::Scope { body } => {
                self.scope_depth += 1;
                self.check_block(body, None);
                self.scope_depth -= 1;
            }
            StmtKind::Return(opt_expr) => {
                let expected = self.expected_return.clone();
                let actual = match opt_expr {
                    Some(e) => self.check_expr(e, Some(&expected)),
                    None => Type::Unit,
                };
                if !expected.is_error() && !actual.is_error() && actual != expected {
                    let mut diag = Diagnostic::error(
                        "E0203",
                        format!(
                            "mismatched return type: expected `{}`, found `{}`",
                            expected, actual
                        ),
                        opt_expr.as_ref().map(|e| e.span).unwrap_or(stmt.span),
                    )
                    .with_primary_label(format!("expected `{}`, found `{}`", expected, actual));
                    if let Some(ret_span) = self.return_type_span {
                        diag = diag.with_secondary_span(
                            ret_span,
                            format!("expected `{}` because of return type", expected),
                        );
                    }
                    self.errors.push(diag);
                }
            }
            StmtKind::Break => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::error(
                        "E0209",
                        "`break` outside of a loop",
                        stmt.span,
                    ));
                }
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::error(
                        "E0210",
                        "`continue` outside of a loop",
                        stmt.span,
                    ));
                }
            }
            StmtKind::Error => {}
        }
    }

    fn check_expr(&mut self, expr: &Expr, expected: Option<&Type>) -> Type {
        let ty = match &expr.kind {
            ExprKind::IntLit(_) => match expected {
                Some(t) if t.is_integer() => t.clone(),
                _ => Type::I64,
            },
            ExprKind::FloatLit(_) => match expected {
                Some(Type::F32) => Type::F32,
                _ => Type::F64,
            },
            ExprKind::BoolLit(_) => Type::Bool,
            ExprKind::StringLit(_) => match expected {
                Some(Type::RawPtr {
                    mutable: false,
                    inner,
                }) if **inner == Type::U8 => Type::RawPtr {
                    mutable: false,
                    inner: Box::new(Type::U8),
                },
                _ => Type::Str,
            },
            ExprKind::UnitLit => Type::Unit,
            ExprKind::Ident(name) => match self.lookup(name) {
                Some(t) => t,
                None => {
                    if let Some(st) = self.statics.get(name) {
                        if st.mutable && self.unsafe_depth == 0 {
                            self.errors.push(
                                Diagnostic::error(
                                    "E0404",
                                    format!(
                                        "use of mutable static `{}` requires an `unsafe` block or `unsafe fn`",
                                        name
                                    ),
                                    expr.span,
                                )
                                .with_note(
                                    "mutable global state can cause data races and aliasing violations",
                                    Some(st.span),
                                ),
                            );
                        }
                        st.ty.clone()
                    } else if name == "None" {
                        if let Some(Type::Enum(en)) = expected {
                            if let Some(einfo) = self.enums.get(en) {
                                if einfo.variants.iter().any(|v| v.name == "None" && v.fields.is_empty()) {
                                    Type::Enum(en.clone())
                                } else {
                                    self.errors.push(Diagnostic::error(
                                        "E0211",
                                        format!("enum `{}` has no variant `None`", en),
                                        expr.span,
                                    ));
                                    Type::Error
                                }
                            } else {
                                Type::Error
                            }
                        } else if let Some(en) = self
                            .enums
                            .keys()
                            .find(|k| k.starts_with("Option__") || *k == "Option")
                        {
                            Type::Enum(en.clone())
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0211",
                                "cannot infer type for `None`; add a type annotation like `let x: Option<i64> = None;`",
                                expr.span,
                            ));
                            Type::Error
                        }
                    } else if let Some(sig) = self.functions.get(name) {
                        Type::FnPtr {
                            params: sig.params.iter().map(|(_, _, t)| t.clone()).collect(),
                            ret: Box::new(sig.return_type.clone()),
                        }
                    } else {
                        let candidates = self
                            .scopes
                            .iter()
                            .flat_map(|s| s.keys().map(|k| k.as_str()))
                            .chain(self.statics.keys().map(|k| k.as_str()))
                            .chain(self.functions.keys().map(|k| k.as_str()));
                        let suggestions = suggest_near_names(name, candidates, 3);
                        let mut diag = Diagnostic::error(
                            "E0211",
                            format!("undefined variable `{}`", name),
                            expr.span,
                        )
                        .with_primary_label("not found in this scope");
                        if let Some(note) = format_suggestion_note(&suggestions) {
                            diag = diag.with_note(note, None);
                        }
                        if let Some(best) = suggestions.first() {
                            diag = diag.with_fix(DiagnosticFix::new(
                                format!("replace with `{}`", best),
                                expr.span,
                                best.clone(),
                                FixApplicability::MaybeIncorrect,
                            ));
                        }
                        self.errors.push(diag);
                        Type::Error
                    }
                }
            },
            ExprKind::Error => Type::Error,
            ExprKind::Unary { op, expr: inner } => {
                let inner_ty = self.check_expr(inner, expected);
                if inner_ty.is_error() {
                    return Type::Error;
                }
                match op {
                    UnaryOp::Neg => {
                        let valid = inner_ty.is_signed_int()
                            || inner_ty.is_float()
                            || matches!(
                                &inner_ty,
                                Type::Simd { elem, .. }
                                    if elem.is_signed_int() || elem.is_float()
                            );
                        if !valid {
                            self.errors.push(Diagnostic::error(
                                "E0212",
                                format!("cannot apply unary `-` to type `{}`", inner_ty),
                                expr.span,
                            ));
                        }
                        inner_ty
                    }
                    UnaryOp::Not => {
                        if inner_ty == Type::Bool {
                            Type::Bool
                        } else if inner_ty.is_integer() {
                            inner_ty
                        } else if matches!(
                            &inner_ty,
                            Type::Simd { elem, .. } if elem.is_integer() || **elem == Type::Bool
                        ) {
                            inner_ty
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0212",
                                format!("cannot apply `!` to type `{}`", inner_ty),
                                expr.span,
                            ));
                            Type::Bool
                        }
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let lhs_ty = self.check_expr(lhs, expected);
                let rhs_ty = self.check_expr(rhs, Some(&lhs_ty));
                if lhs_ty.is_error() || rhs_ty.is_error() {
                    return Type::Error;
                }
                if lhs_ty != rhs_ty {
                    self.errors.push(
                        Diagnostic::error(
                            "E0213",
                            format!(
                                "mismatched operand types for `{:?}`: `{}` and `{}`",
                                op, lhs_ty, rhs_ty
                            ),
                            expr.span,
                        )
                        .with_primary_label(format!("cannot apply `{:?}` to `{}` and `{}`", op, lhs_ty, rhs_ty))
                        .with_secondary_span(lhs.span, format!("this has type `{}`", lhs_ty))
                        .with_secondary_span(rhs.span, format!("this has type `{}`", rhs_ty)),
                    );
                }
                match op {
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                        let valid = lhs_ty.is_numeric()
                            || matches!(&lhs_ty, Type::Simd { elem, .. } if elem.is_numeric());
                        if !valid {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("arithmetic operator requires numeric type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        lhs_ty
                    }
                    BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                        let valid = lhs_ty.is_integer()
                            || matches!(
                                &lhs_ty,
                                Type::Simd { elem, .. } if elem.is_integer() || **elem == Type::Bool
                            );
                        if !valid {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("bitwise operator requires integer type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        lhs_ty
                    }
                    BinaryOp::Shl | BinaryOp::Shr => {
                        let valid = lhs_ty.is_integer()
                            || matches!(&lhs_ty, Type::Simd { elem, .. } if elem.is_integer());
                        if !valid {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("bitwise operator requires integer type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        lhs_ty
                    }
                    BinaryOp::Eq | BinaryOp::Ne => Type::Bool,
                    BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                        if !lhs_ty.is_numeric() {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("comparison requires numeric type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        Type::Bool
                    }
                    BinaryOp::And | BinaryOp::Or => {
                        if lhs_ty != Type::Bool {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("logical operator requires `bool`, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        Type::Bool
                    }
                }
            }
            ExprKind::Borrow { mutable, expr: inner } => {
                let inner_ty = self.check_expr(inner, None);
                Type::Ref {
                    mutable: *mutable,
                    inner: Box::new(inner_ty),
                }
            }
            ExprKind::Deref(inner) => {
                let inner_ty = self.check_expr(inner, None);
                if inner_ty.is_error() {
                    return Type::Error;
                }
                match inner_ty {
                    Type::Ref { inner, .. } => *inner,
                    Type::Box(inner) => *inner,
                    Type::RawPtr { inner, .. } => {
                        if self.unsafe_depth == 0 {
                            self.errors.push(
                                Diagnostic::error(
                                    "E0401",
                                    "dereference of raw pointer requires an `unsafe` block or `unsafe fn`",
                                    expr.span,
                                )
                                .with_note(
                                    "raw pointers may be null, misaligned, or dangling",
                                    None,
                                ),
                            );
                        }
                        *inner
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0215",
                            format!("cannot dereference type `{}`", other),
                            expr.span,
                        ));
                        other
                    }
                }
            }
            ExprKind::Call { callee, args, .. } => self.check_call(callee, args, expected, expr.span),
            ExprKind::SimdAssociatedCall { ty, method, args } => {
                self.check_simd_associated_call(ty, method, args, expr.span)
            }
            ExprKind::StructLit { name, fields, .. } => {
                let Some(info) = self.structs.get(name) else {
                    let suggestions = suggest_near_names(
                        name,
                        self.structs.keys().map(|s| s.as_str()),
                        3,
                    );
                    let mut diag = Diagnostic::error(
                        "E0216",
                        format!("unknown struct `{}`", name),
                        expr.span,
                    )
                    .with_primary_label("not found in this scope");
                    if let Some(note) = format_suggestion_note(&suggestions) {
                        diag = diag.with_note(note, None);
                    }
                    if let Some(best) = suggestions.first() {
                        let name_span = Span::new(expr.span.start, expr.span.start + name.len());
                        diag = diag.with_fix(DiagnosticFix::new(
                            format!("replace with `{}`", best),
                            name_span,
                            best.clone(),
                            FixApplicability::MaybeIncorrect,
                        ));
                    }
                    self.errors.push(diag);
                    return Type::Error;
                };
                if fields.len() != info.fields.len() {
                    self.errors.push(Diagnostic::error(
                        "E0217",
                        format!(
                            "struct `{}` expects {} fields, found {}",
                            name,
                            info.fields.len(),
                            fields.len()
                        ),
                        expr.span,
                    ));
                }
                for (fname, fexpr) in fields {
                    if let Some((_, expected_ty)) = info.fields.iter().find(|(n, _)| n == fname) {
                        let actual = self.check_expr(fexpr, Some(expected_ty));
                        if !actual.is_error() && !expected_ty.is_error() && &actual != expected_ty {
                            self.errors.push(Diagnostic::error(
                                "E0218",
                                format!(
                                    "field `{}` of `{}` expects `{}`, found `{}`",
                                    fname, name, expected_ty, actual
                                ),
                                fexpr.span,
                            ));
                        }
                    } else {
                        let suggestions = suggest_near_names(
                            fname,
                            info.fields.iter().map(|(n, _)| n.as_str()),
                            3,
                        );
                        let mut diag = Diagnostic::error(
                            "E0219",
                            format!("struct `{}` has no field `{}`", name, fname),
                            fexpr.span,
                        );
                        if let Some(note) = format_suggestion_note(&suggestions) {
                            diag = diag.with_note(note, None);
                        }
                        self.errors.push(diag);
                    }
                }
                Type::Struct(name.clone())
            }
            ExprKind::FieldAccess { base, field } => {
                let base_ty = self.check_expr(base, None);
                if base_ty.is_error() {
                    return Type::Error;
                }
                let struct_name = match &base_ty {
                    Type::Struct(n) => Some(n.as_str()),
                    Type::Ref { inner, .. } => match inner.as_ref() {
                        Type::Struct(n) => Some(n.as_str()),
                        _ => None,
                    },
                    Type::Box(inner) => match inner.as_ref() {
                        Type::Struct(n) => Some(n.as_str()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(sname) = struct_name {
                    if let Some(info) = self.structs.get(sname) {
                        if let Some((_, fty)) = info.fields.iter().find(|(n, _)| n == field) {
                            fty.clone()
                        } else {
                            let suggestions = suggest_near_names(
                                field,
                                info.fields.iter().map(|(n, _)| n.as_str()),
                                3,
                            );
                            let field_span = Span::new(
                                expr.span.end.saturating_sub(field.len()),
                                expr.span.end,
                            );
                            let mut diag = Diagnostic::error(
                                "E0219",
                                format!("struct `{}` has no field `{}`", sname, field),
                                expr.span,
                            )
                            .with_primary_label(format!("unknown field on `{}`", sname));
                            if let Some(note) = format_suggestion_note(&suggestions) {
                                diag = diag.with_note(note, None);
                            }
                            if let Some(best) = suggestions.first() {
                                diag = diag.with_fix(DiagnosticFix::new(
                                    format!("replace with `{}`", best),
                                    field_span,
                                    best.clone(),
                                    FixApplicability::MaybeIncorrect,
                                ));
                            }
                            self.errors.push(diag);
                            Type::Error
                        }
                    } else {
                        Type::Error
                    }
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0220",
                        format!("cannot access field `{}` on type `{}`", field, base_ty),
                        expr.span,
                    ));
                    Type::Error
                }
            }
            ExprKind::ArrayLit(elems) => {
                let expected_elem = match expected {
                    Some(Type::Array { elem, .. }) => Some(elem.as_ref()),
                    _ => None,
                };
                if elems.is_empty() {
                    let elem_ty = expected_elem.cloned().unwrap_or(Type::I64);
                    Type::Array {
                        elem: Box::new(elem_ty),
                        len: 0,
                    }
                } else {
                    let first_ty = self.check_expr(&elems[0], expected_elem);
                    for e in &elems[1..] {
                        let t = self.check_expr(e, Some(&first_ty));
                        if !first_ty.is_error() && !t.is_error() && t != first_ty {
                            self.errors.push(Diagnostic::error(
                                "E0221",
                                format!(
                                    "array element type mismatch: expected `{}`, found `{}`",
                                    first_ty, t
                                ),
                                e.span,
                            ));
                        }
                    }
                    Type::Array {
                        elem: Box::new(first_ty),
                        len: elems.len(),
                    }
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                let expected_elem = match expected {
                    Some(Type::Array { elem, .. }) => Some(elem.as_ref()),
                    _ => None,
                };
                let elem_ty = self.check_expr(value, expected_elem);
                if !elem_ty.is_error() && !elem_ty.is_copy() {
                    self.errors.push(
                        Diagnostic::error(
                            "E0228",
                            format!(
                                "cannot repeat non-Copy value of type `{}` in array repeat expression",
                                elem_ty
                            ),
                            value.span,
                        )
                        .with_note(
                            "array repeat `[val; N]` requires the element type to implement `Copy` so it can be duplicated safely",
                            None,
                        ),
                    );
                }
                Type::Array {
                    elem: Box::new(elem_ty),
                    len: *len,
                }
            }
            ExprKind::Index { base, index } => {
                let base_ty = self.check_expr(base, None);
                let idx_ty = self.check_expr(index, Some(&Type::I64));
                if !idx_ty.is_error() && !idx_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0222",
                        format!("array index must be an integer, found `{}`", idx_ty),
                        index.span,
                    ));
                }
                if base_ty.is_error() {
                    return Type::Error;
                }
                match base_ty {
                    Type::Array { elem, .. } => *elem,
                    Type::Ref { inner, .. } => match *inner {
                        Type::Array { elem, .. } => *elem,
                        other => {
                            self.errors.push(Diagnostic::error(
                                "E0223",
                                format!("cannot index into type `{}`", other),
                                expr.span,
                            ));
                            Type::I64
                        }
                    },
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0223",
                            format!("cannot index into type `{}`", other),
                            expr.span,
                        ));
                        Type::I64
                    }
                }
            }
            ExprKind::Cast { expr: inner, ty } => {
                let from_ty = self.check_expr(inner, None);
                match resolve_type_with_enums(ty, self.structs, self.enums) {
                    Ok(to_ty) => {
                        let is_safe_cast =
                            (from_ty.is_numeric() || from_ty == Type::Bool) && to_ty.is_numeric();
                        let is_unchecked_cast = matches!(
                            (&from_ty, &to_ty),
                            (
                                Type::Ref { .. } | Type::RawPtr { .. },
                                Type::RawPtr { .. }
                            ) | (Type::I64 | Type::U64, Type::RawPtr { .. })
                                | (Type::RawPtr { .. }, Type::I64 | Type::U64)
                        );
                        if from_ty.is_error() || to_ty.is_error() || is_safe_cast {
                            // Allowed in safe and unsafe contexts (or poisoned error type)
                        } else if is_unchecked_cast {
                            if self.unsafe_depth == 0 {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0405",
                                        format!(
                                            "unchecked cast from `{}` to `{}` requires an `unsafe` block or `unsafe fn`",
                                            from_ty, to_ty
                                        ),
                                        expr.span,
                                    )
                                    .with_note(
                                        "pointer and reference casts can bypass type and provenance safety",
                                        None,
                                    ),
                                );
                            }
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0224",
                                format!("invalid cast from `{}` to `{}`", from_ty, to_ty),
                                expr.span,
                            ));
                        }
                        to_ty
                    }
                    Err(e) => {
                        self.errors.push(e);
                        from_ty
                    }
                }
            }
            ExprKind::UnsafeBlock(block) => {
                self.unsafe_depth += 1;
                let ty = self.check_block(block, expected);
                self.unsafe_depth -= 1;
                ty
            }
            ExprKind::Await(inner) => {
                if !self.in_async_fn {
                    self.errors.push(Diagnostic::error(
                        "E0260",
                        "`await` is only allowed inside an `async fn`",
                        expr.span,
                    ));
                }
                let fut_ty = self.check_expr(inner, None);
                if let Some(ref mut captured) = self.async_frame_locals {
                    if !matches!(&fut_ty, Type::Struct(s) if s == "__YieldNow") {
                        captured.push((
                            format!("__await_{}", inner.id),
                            fut_ty.clone(),
                            inner.span,
                        ));
                    }
                }
                match &fut_ty {
                    Type::Struct(s) if s == "__YieldNow" => Type::Unit,
                    Type::Struct(s) if s.starts_with("__AsyncFrame_") => {
                        let target_fn = &s["__AsyncFrame_".len()..];
                        self.functions
                            .get(target_fn)
                            .map(|sig| sig.return_type.clone())
                            .unwrap_or(Type::Unit)
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0261",
                            format!("cannot `await` value of non-Future type `{}`", other),
                            inner.span,
                        ));
                        Type::Unit
                    }
                }
            }
            ExprKind::EnumVariant {
                enum_name,
                variant,
                fields,
            } => self.check_enum_variant(
                enum_name.as_deref().unwrap_or(""),
                variant,
                fields,
                expected,
                expr.span,
            ),
            ExprKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, arms, expected, expr.span)
            }
            ExprKind::Try(inner) => self.check_try(inner, expr.span),
            ExprKind::BlockExpr(block) => self.check_block(block, expected),
            ExprKind::IfExpr {
                cond,
                then_block,
                else_block,
            } => {
                let cond_ty = self.check_expr(cond, Some(&Type::Bool));
                if !cond_ty.is_error() && cond_ty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0207",
                        format!("`if` condition must be `bool`, found `{}`", cond_ty),
                        cond.span,
                    ));
                }
                let then_ty = self.check_block(then_block, expected);
                if let Some(eb) = else_block {
                    let else_ty = self.check_block(eb, Some(&then_ty));
                    if !then_ty.is_error() && !else_ty.is_error() && then_ty != else_ty {
                        self.errors.push(Diagnostic::error(
                            "E0241",
                            format!(
                                "`if` and `else` have incompatible types: `{}` vs `{}`",
                                then_ty, else_ty
                            ),
                            expr.span,
                        ));
                    }
                    then_ty
                } else {
                    Type::Unit
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.check_method_call(expr.id, receiver, method, args, expr.span),
            ExprKind::CallExpr { callee, args } => {
                self.check_call_expr(expr.id, callee, args, expr.span)
            }
            ExprKind::PathCall { path, args } => {
                let mangled_fn = path.join("__");
                if self.functions.contains_key(&mangled_fn) {
                    self.check_call(&mangled_fn, args, expected, expr.span)
                } else if path.len() >= 2 {
                    let enum_name = path[..path.len() - 1].join("__");
                    let variant = &path[path.len() - 1];
                    let vargs = if args.is_empty() {
                        EnumVariantInit::Unit
                    } else {
                        EnumVariantInit::Tuple(args.clone())
                    };
                    self.check_enum_variant(&enum_name, variant, &vargs, expected, expr.span)
                } else {
                    for a in args {
                        self.check_expr(a, None);
                    }
                    self.errors.push(Diagnostic::error(
                        "E0227",
                        format!("undefined associated item `{}`", path.join("::")),
                        expr.span,
                    ));
                    Type::Error
                }
            }
            ExprKind::Closure {
                params,
                return_type,
                body,
            } => {
                self.scopes.push(HashMap::new());
                let mut param_tys = Vec::new();
                for p in params {
                    let pty = match &p.ty {
                        Some(te) => resolve_type_with_enums(te, self.structs, self.enums)
                            .unwrap_or(Type::I64),
                        None => Type::I64,
                    };
                    self.insert(p.name.clone(), pty.clone());
                    param_tys.push(pty);
                }
                let exp_ret = return_type.as_ref().and_then(|rt| {
                    resolve_type_with_enums(rt, self.structs, self.enums).ok()
                });
                let body_ty = self.check_expr(body, exp_ret.as_ref());
                self.scopes.pop();
                Type::FnPtr {
                    params: param_tys,
                    ret: Box::new(exp_ret.unwrap_or(body_ty)),
                }
            }
        };
        self.expr_types.insert(expr.id, ty.clone());
        ty
    }

    fn check_simd_associated_call(
        &mut self,
        ty_expr: &TypeExpr,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> Type {
        let resolved = match resolve_type(ty_expr, self.structs) {
            Ok(t) => t,
            Err(e) => {
                self.errors.push(e);
                for a in args {
                    self.check_expr(a, None);
                }
                return Type::Unit;
            }
        };
        match method {
            "splat" => self.check_simd_call("simd_splat", args, Some(&resolved), span),
            "from_array" => self.check_simd_call("simd_from_array", args, Some(&resolved), span),
            "load" => self.check_simd_call("simd_load", args, Some(&resolved), span),
            "load_masked" => self.check_simd_call("simd_load_masked", args, Some(&resolved), span),
            other => {
                self.errors.push(Diagnostic::error(
                    "E0227",
                    format!("unknown SIMD associated function `{}::{}`", resolved, other),
                    span,
                ));
                for a in args {
                    self.check_expr(a, None);
                }
                resolved
            }
        }
    }

    fn check_simd_call(
        &mut self,
        callee: &str,
        args: &[Expr],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        match callee {
            "simd_splat" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_splat` expects 1 argument, found {}", args.len()),
                        span,
                    ));
                    return expected.cloned().unwrap_or(Type::Unit);
                }
                if let Some(Type::Simd { elem, lanes }) = expected {
                    let actual = self.check_expr(&args[0], Some(elem));
                    if actual != **elem {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_splat` expects `{}`, found `{}`", elem, actual),
                            args[0].span,
                        ));
                    }
                    Type::Simd {
                        elem: elem.clone(),
                        lanes: *lanes,
                    }
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0232",
                        "`simd_splat` requires a known `Simd<T, N>` target type (use `Simd<T, N>::splat(v)` or a type annotation)",
                        span,
                    ));
                    self.check_expr(&args[0], None);
                    Type::Unit
                }
            }
            "simd_from_array" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_from_array` expects 1 argument, found {}", args.len()),
                        span,
                    ));
                    return expected.cloned().unwrap_or(Type::Unit);
                }
                let expected_arr = match expected {
                    Some(Type::Simd { elem, lanes }) => Some(Type::Array {
                        elem: elem.clone(),
                        len: *lanes,
                    }),
                    _ => None,
                };
                let arg_ty = self.check_expr(&args[0], expected_arr.as_ref());
                match arg_ty {
                    Type::Array { elem, len } => {
                        if !elem.is_simd_lane() {
                            self.errors.push(Diagnostic::error(
                                "E0230",
                                format!("unsupported SIMD lane type `{}`", elem),
                                args[0].span,
                            ));
                        }
                        if !len.is_power_of_two() || len < 2 || len > 64 {
                            self.errors.push(Diagnostic::error(
                                "E0231",
                                format!("unsupported SIMD lane count `{}` (must be a power of two between 2 and 64)", len),
                                args[0].span,
                            ));
                        }
                        Type::Simd { elem, lanes: len }
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_from_array` expects an array `[T; N]`, found `{}`", other),
                            args[0].span,
                        ));
                        expected.cloned().unwrap_or(Type::Unit)
                    }
                }
            }
            "simd_to_array" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_to_array` expects 1 argument, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let vty = self.check_expr(&args[0], None);
                match vty {
                    Type::Simd { elem, lanes } => Type::Array { elem, len: lanes },
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_to_array` expects `Simd<T, N>`, found `{}`", other),
                            args[0].span,
                        ));
                        Type::Unit
                    }
                }
            }
            "simd_extract" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_extract` expects 2 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::I64;
                }
                let vty = self.check_expr(&args[0], None);
                let idx_ty = self.check_expr(&args[1], Some(&Type::I64));
                if !idx_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_extract` lane index must be an integer, found `{}`", idx_ty),
                        args[1].span,
                    ));
                }
                match vty {
                    Type::Simd { elem, lanes } => {
                        if let ExprKind::IntLit(k) = args[1].kind {
                            if k < 0 || (k as usize) >= lanes {
                                self.errors.push(Diagnostic::error(
                                    "E0233",
                                    format!(
                                        "SIMD lane index {} out of bounds for `Simd<{}, {}>`",
                                        k, elem, lanes
                                    ),
                                    args[1].span,
                                ));
                            }
                        }
                        *elem
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_extract` expects `Simd<T, N>`, found `{}`", other),
                            args[0].span,
                        ));
                        Type::I64
                    }
                }
            }
            "simd_insert" => {
                if args.len() != 3 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_insert` expects 3 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let vty = self.check_expr(&args[0], expected);
                let idx_ty = self.check_expr(&args[1], Some(&Type::I64));
                if !idx_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_insert` lane index must be an integer, found `{}`", idx_ty),
                        args[1].span,
                    ));
                }
                match &vty {
                    Type::Simd { elem, lanes } => {
                        if let ExprKind::IntLit(k) = args[1].kind {
                            if k < 0 || (k as usize) >= *lanes {
                                self.errors.push(Diagnostic::error(
                                    "E0233",
                                    format!(
                                        "SIMD lane index {} out of bounds for `Simd<{}, {}>`",
                                        k, elem, lanes
                                    ),
                                    args[1].span,
                                ));
                            }
                        }
                        let val_ty = self.check_expr(&args[2], Some(elem));
                        if val_ty != **elem {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!("`simd_insert` value expects `{}`, found `{}`", elem, val_ty),
                                args[2].span,
                            ));
                        }
                        vty
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_insert` expects `Simd<T, N>`, found `{}`", other),
                            args[0].span,
                        ));
                        self.check_expr(&args[2], None);
                        Type::Unit
                    }
                }
            }
            "simd_fma" => {
                if args.len() != 3 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_fma` expects 3 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let a_ty = self.check_expr(&args[0], expected);
                let b_ty = self.check_expr(&args[1], Some(&a_ty));
                let c_ty = self.check_expr(&args[2], Some(&a_ty));
                match &a_ty {
                    Type::Simd { elem, .. } if elem.is_float() => {
                        if b_ty != a_ty || c_ty != a_ty {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "`simd_fma` operands must all have type `{}`, found `{}`, `{}`",
                                    a_ty, b_ty, c_ty
                                ),
                                span,
                            ));
                        }
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_fma` requires floating-point `Simd<f32|f64, N>`, found `{}`", other),
                            args[0].span,
                        ));
                    }
                }
                a_ty
            }
            "simd_eq" | "simd_ne" | "simd_lt" | "simd_le" | "simd_gt" | "simd_ge" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 2 arguments, found {}", callee, args.len()),
                        span,
                    ));
                    return Type::Bool;
                }
                let a_ty = self.check_expr(&args[0], None);
                let b_ty = self.check_expr(&args[1], Some(&a_ty));
                if a_ty != b_ty {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`{}` operand mismatch: `{}` and `{}`", callee, a_ty, b_ty),
                        span,
                    ));
                }
                match a_ty {
                    Type::Simd { elem, lanes } => {
                        if !elem.is_numeric() && !matches!(callee, "simd_eq" | "simd_ne") {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!("`{}` requires numeric SIMD lanes, found `{}`", callee, elem),
                                args[0].span,
                            ));
                        }
                        Type::Simd {
                            elem: Box::new(Type::Bool),
                            lanes,
                        }
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `Simd<T, N>`, found `{}`", callee, other),
                            args[0].span,
                        ));
                        Type::Bool
                    }
                }
            }
            "simd_select" => {
                if args.len() != 3 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_select` expects 3 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let m_ty = self.check_expr(&args[0], None);
                let a_ty = self.check_expr(&args[1], expected);
                let b_ty = self.check_expr(&args[2], Some(&a_ty));
                match (&m_ty, &a_ty) {
                    (
                        Type::Simd {
                            elem: me,
                            lanes: ml,
                        },
                        Type::Simd { lanes: al, .. },
                    ) if **me == Type::Bool && ml == al => {
                        if b_ty != a_ty {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "`simd_select` branches must match: expected `{}`, found `{}`",
                                    a_ty, b_ty
                                ),
                                args[2].span,
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "`simd_select` expects `(Simd<bool, N>, Simd<T, N>, Simd<T, N>)`, found `({}, {}, {})`",
                                m_ty, a_ty, b_ty
                            ),
                            span,
                        ));
                    }
                }
                a_ty
            }
            "simd_any" | "simd_all" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                    return Type::Bool;
                }
                let m_ty = self.check_expr(&args[0], None);
                if !matches!(&m_ty, Type::Simd { elem, .. } if **elem == Type::Bool) {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`{}` expects `Simd<bool, N>`, found `{}`", callee, m_ty),
                        args[0].span,
                    ));
                }
                Type::Bool
            }
            "simd_bitmask" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_bitmask` expects 1 argument, found {}", args.len()),
                        span,
                    ));
                    return Type::U64;
                }
                let m_ty = self.check_expr(&args[0], None);
                if !matches!(&m_ty, Type::Simd { elem, .. } if **elem == Type::Bool) {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_bitmask` expects `Simd<bool, N>`, found `{}`", m_ty),
                        args[0].span,
                    ));
                }
                Type::U64
            }
            "simd_reduce_add"
            | "simd_reduce_mul"
            | "simd_reduce_min"
            | "simd_reduce_max"
            | "simd_reduce_and"
            | "simd_reduce_or"
            | "simd_reduce_xor" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                    return Type::I64;
                }
                let vty = self.check_expr(&args[0], None);
                match vty {
                    Type::Simd { elem, .. } => {
                        let is_bit = matches!(
                            callee,
                            "simd_reduce_and" | "simd_reduce_or" | "simd_reduce_xor"
                        );
                        if is_bit && !elem.is_integer() {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!("`{}` requires integer SIMD lanes, found `{}`", callee, elem),
                                args[0].span,
                            ));
                        } else if !is_bit && !elem.is_numeric() {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!("`{}` requires numeric SIMD lanes, found `{}`", callee, elem),
                                args[0].span,
                            ));
                        }
                        *elem
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `Simd<T, N>`, found `{}`", callee, other),
                            args[0].span,
                        ));
                        Type::I64
                    }
                }
            }
            "simd_shuffle" => {
                if args.len() != 3 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_shuffle` expects 3 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let a_ty = self.check_expr(&args[0], expected);
                let b_ty = self.check_expr(&args[1], Some(&a_ty));
                self.check_expr(&args[2], None);
                if a_ty != b_ty {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_shuffle` vector operands must match: `{}` and `{}`", a_ty, b_ty),
                        span,
                    ));
                }
                if let Type::Simd { lanes, .. } = &a_ty {
                    self.check_shuffle_indices(&args[2], *lanes, (*lanes) * 2);
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_shuffle` expects `Simd<T, N>`, found `{}`", a_ty),
                        args[0].span,
                    ));
                }
                a_ty
            }
            "simd_swizzle" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_swizzle` expects 2 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let a_ty = self.check_expr(&args[0], expected);
                self.check_expr(&args[1], None);
                if let Type::Simd { lanes, .. } = &a_ty {
                    self.check_shuffle_indices(&args[1], *lanes, *lanes);
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_swizzle` expects `Simd<T, N>`, found `{}`", a_ty),
                        args[0].span,
                    ));
                }
                a_ty
            }
            "simd_load" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_load` expects 2 arguments, found {}", args.len()),
                        span,
                    ));
                    return expected.cloned().unwrap_or(Type::Unit);
                }
                let arr_ref_ty = self.check_expr(&args[0], None);
                let off_ty = self.check_expr(&args[1], Some(&Type::I64));
                if !off_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_load` offset must be an integer, found `{}`", off_ty),
                        args[1].span,
                    ));
                }
                let Some(Type::Simd { elem, lanes }) = expected else {
                    self.errors.push(Diagnostic::error(
                        "E0232",
                        "`simd_load` requires a known `Simd<T, N>` target type (use `Simd<T, N>::load(&arr, offset)` or a type annotation)",
                        span,
                    ));
                    return Type::Unit;
                };
                self.check_simd_mem_ref(&arr_ref_ty, false, elem, *lanes, &args[0], &args[1], span);
                Type::Simd {
                    elem: elem.clone(),
                    lanes: *lanes,
                }
            }
            "simd_store" => {
                if args.len() != 3 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_store` expects 3 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let arr_ref_ty = self.check_expr(&args[0], None);
                let off_ty = self.check_expr(&args[1], Some(&Type::I64));
                let vec_ty = self.check_expr(&args[2], None);
                if !off_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_store` offset must be an integer, found `{}`", off_ty),
                        args[1].span,
                    ));
                }
                match &vec_ty {
                    Type::Simd { elem, lanes } => {
                        self.check_simd_mem_ref(
                            &arr_ref_ty,
                            true,
                            elem,
                            *lanes,
                            &args[0],
                            &args[1],
                            span,
                        );
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_store` value must be `Simd<T, N>`, found `{}`", other),
                            args[2].span,
                        ));
                    }
                }
                Type::Unit
            }
            "simd_load_masked" => {
                if args.len() != 4 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_load_masked` expects 4 arguments, found {}", args.len()),
                        span,
                    ));
                    return expected.cloned().unwrap_or(Type::Unit);
                }
                let arr_ref_ty = self.check_expr(&args[0], None);
                let off_ty = self.check_expr(&args[1], Some(&Type::I64));
                let mask_ty = self.check_expr(&args[2], None);
                let def_ty = self.check_expr(&args[3], expected);
                if !off_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_load_masked` offset must be an integer, found `{}`", off_ty),
                        args[1].span,
                    ));
                }
                match &def_ty {
                    Type::Simd { elem, lanes } => {
                        let expected_mask = Type::Simd {
                            elem: Box::new(Type::Bool),
                            lanes: *lanes,
                        };
                        if mask_ty != expected_mask {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "`simd_load_masked` mask expects `{}`, found `{}`",
                                    expected_mask, mask_ty
                                ),
                                args[2].span,
                            ));
                        }
                        self.check_simd_mem_ref(
                            &arr_ref_ty,
                            false,
                            elem,
                            *lanes,
                            &args[0],
                            &args[1],
                            span,
                        );
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_load_masked` default value must be `Simd<T, N>`, found `{}`", other),
                            args[3].span,
                        ));
                    }
                }
                def_ty
            }
            "simd_store_masked" => {
                if args.len() != 4 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`simd_store_masked` expects 4 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let arr_ref_ty = self.check_expr(&args[0], None);
                let off_ty = self.check_expr(&args[1], Some(&Type::I64));
                let mask_ty = self.check_expr(&args[2], None);
                let vec_ty = self.check_expr(&args[3], None);
                if !off_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`simd_store_masked` offset must be an integer, found `{}`", off_ty),
                        args[1].span,
                    ));
                }
                match &vec_ty {
                    Type::Simd { elem, lanes } => {
                        let expected_mask = Type::Simd {
                            elem: Box::new(Type::Bool),
                            lanes: *lanes,
                        };
                        if mask_ty != expected_mask {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "`simd_store_masked` mask expects `{}`, found `{}`",
                                    expected_mask, mask_ty
                                ),
                                args[2].span,
                            ));
                        }
                        self.check_simd_mem_ref(
                            &arr_ref_ty,
                            true,
                            elem,
                            *lanes,
                            &args[0],
                            &args[1],
                            span,
                        );
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`simd_store_masked` value must be `Simd<T, N>`, found `{}`", other),
                            args[3].span,
                        ));
                    }
                }
                Type::Unit
            }
            _ => Type::Unit,
        }
    }

    fn check_shuffle_indices(&mut self, idx_expr: &Expr, expected_lanes: usize, max_idx: usize) {
        match &idx_expr.kind {
            ExprKind::ArrayLit(items) => {
                if items.len() != expected_lanes {
                    self.errors.push(Diagnostic::error(
                        "E0232",
                        format!(
                            "SIMD shuffle mask must have {} lane indices, found {}",
                            expected_lanes,
                            items.len()
                        ),
                        idx_expr.span,
                    ));
                    return;
                }
                for item in items {
                    match item.kind {
                        ExprKind::IntLit(v) if v >= 0 && (v as usize) < max_idx => {}
                        ExprKind::IntLit(v) => {
                            self.errors.push(Diagnostic::error(
                                "E0233",
                                format!(
                                    "SIMD shuffle lane index {} out of bounds (expected 0..{})",
                                    v, max_idx
                                ),
                                item.span,
                            ));
                        }
                        _ => {
                            self.errors.push(Diagnostic::error(
                                "E0232",
                                "SIMD shuffle lane indices must be compile-time integer literals",
                                item.span,
                            ));
                        }
                    }
                }
            }
            _ => {
                self.errors.push(Diagnostic::error(
                    "E0232",
                    "SIMD shuffle mask must be a constant integer array literal",
                    idx_expr.span,
                ));
            }
        }
    }

    fn check_simd_mem_ref(
        &mut self,
        arr_ref_ty: &Type,
        require_mut: bool,
        elem: &Type,
        lanes: usize,
        arr_expr: &Expr,
        offset_expr: &Expr,
        span: Span,
    ) {
        match arr_ref_ty {
            Type::Ref { mutable, inner } => {
                if require_mut && !*mutable {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("SIMD store requires a mutable reference `&mut [{}; N]`, found `{}`", elem, arr_ref_ty),
                        arr_expr.span,
                    ));
                }
                match inner.as_ref() {
                    Type::Array { elem: a_elem, len } => {
                        if a_elem.as_ref() != elem {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "SIMD memory element type mismatch: vector has `{}`, array has `{}`",
                                    elem, a_elem
                                ),
                                arr_expr.span,
                            ));
                        }
                        if lanes > *len {
                            self.errors.push(Diagnostic::error(
                                "E0233",
                                format!(
                                    "out-of-bounds SIMD access: vector width {} exceeds array length {}",
                                    lanes, len
                                ),
                                span,
                            ));
                        } else if let ExprKind::IntLit(off) = offset_expr.kind {
                            if off < 0 || (off as usize) + lanes > *len {
                                self.errors.push(Diagnostic::error(
                                    "E0233",
                                    format!(
                                        "out-of-bounds SIMD access: offset {} with width {} exceeds array length {}",
                                        off, lanes, len
                                    ),
                                    offset_expr.span,
                                ));
                            }
                        }
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("SIMD load/store expects reference to array, found `&{}`", other),
                            arr_expr.span,
                        ));
                    }
                }
            }
            other => {
                self.errors.push(Diagnostic::error(
                    "E0226",
                    format!("SIMD load/store expects reference to array, found `{}`", other),
                    arr_expr.span,
                ));
            }
        }
    }

    fn check_call(&mut self, callee: &str, args: &[Expr], expected: Option<&Type>, span: Span) -> Type {
        // Built-in intrinsics
        if is_simd_builtin(callee) {
            return self.check_simd_call(callee, args, expected, span);
        }
        match callee {
            "cpu_has_avx2" | "cpu_has_fma" | "cpu_has_sse4_2" | "cpu_has_bmi1" | "cpu_has_bmi2" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "assert" => {
                self.check_builtin_args(callee, args, &[Type::Bool], span);
                return Type::Unit;
            }
            "assert_eq" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "panic" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Unit;
            }
            "print_f32" | "println_f32" => {
                self.check_builtin_args(callee, args, &[Type::F32], span);
                return Type::Unit;
            }
            "print_i64" | "println_i64" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                } else {
                    let t = self.check_expr(&args[0], Some(&Type::I64));
                    if t != Type::I64 {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `i64`, found `{}`", callee, t),
                            args[0].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "print_f64" | "println_f64" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                } else {
                    let t = self.check_expr(&args[0], Some(&Type::F64));
                    if t != Type::F64 {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `f64`, found `{}`", callee, t),
                            args[0].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "print_bool" | "println_bool" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                } else {
                    let t = self.check_expr(&args[0], Some(&Type::Bool));
                    if t != Type::Bool {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `bool`, found `{}`", callee, t),
                            args[0].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "print_str" | "println_str" | "rt_panic_str" => {
                self.check_builtin_args(callee, args, &[Type::Str], span);
                return Type::Unit;
            }
            "str_len" => {
                self.check_builtin_args(callee, args, &[Type::Str], span);
                return Type::I64;
            }
            "str_ptr" => {
                self.check_builtin_args(callee, args, &[Type::Str], span);
                return Type::U64;
            }
            "str_byte_at" => {
                self.check_builtin_args(callee, args, &[Type::Str, Type::I64], span);
                return Type::I64;
            }
            "str_eq" => {
                self.check_builtin_args(callee, args, &[Type::Str, Type::Str], span);
                return Type::Bool;
            }
            "str_from_raw" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Str;
            }
            // Isolated std runtime helpers (env, fs, process)
            "rt_env_argc" | "rt_env_cwd_len" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "rt_env_cwd_ptr" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::U64;
            }
            "rt_env_argv_ptr" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::U64;
            }
            "rt_env_argv_len" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "rt_env_get_ptr" | "rt_fs_read_ptr" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::U64;
            }
            "rt_env_get_len" | "rt_fs_read_len" | "rt_fs_mkdir" | "rt_fs_remove" | "rt_proc_run" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "rt_fs_exists" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Bool;
            }
            "rt_env_set" | "rt_fs_write" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "rt_proc_exit" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::Unit;
            }
            "box_new" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`box_new` expects 1 argument, found {}", args.len()),
                        span,
                    ));
                    return Type::Box(Box::new(Type::I64));
                }
                let inner = self.check_expr(&args[0], None);
                return Type::Box(Box::new(inner));
            }
            "size_of" | "align_of" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 type argument, found {}", callee, args.len()),
                        span,
                    ));
                    return Type::I64;
                }
                match &args[0].kind {
                    ExprKind::Ident(type_name) => {
                        if resolve_named_type(type_name, self.structs, args[0].span).is_err() {
                            self.errors.push(Diagnostic::error(
                                "E0203",
                                format!("unknown type `{}` in `{}`", type_name, callee),
                                args[0].span,
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects a type name", callee),
                            args[0].span,
                        ));
                    }
                }
                return Type::I64;
            }
            "offset_of" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!(
                            "`offset_of` expects 2 arguments (StructType, field), found {}",
                            args.len()
                        ),
                        span,
                    ));
                    return Type::I64;
                }
                match (&args[0].kind, &args[1].kind) {
                    (ExprKind::Ident(struct_name), ExprKind::Ident(field_name)) => {
                        if let Some(sinfo) = self.structs.get(struct_name) {
                            if !sinfo.fields.iter().any(|(f, _)| f == field_name) {
                                self.errors.push(Diagnostic::error(
                                    "E0215",
                                    format!(
                                        "struct `{}` has no field `{}` in `offset_of`",
                                        struct_name, field_name
                                    ),
                                    args[1].span,
                                ));
                            }
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0203",
                                format!("unknown struct `{}` in `offset_of`", struct_name),
                                args[0].span,
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            "`offset_of` expects `(StructName, field_name)` identifiers",
                            span,
                        ));
                    }
                }
                return Type::I64;
            }
            "mem_alloc" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::U64;
            }
            "mem_realloc" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64],
                    span,
                );
                return Type::U64;
            }
            "mem_dealloc" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "mem_read_i64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "mem_write_i64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "mem_read_u64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::U64;
            }
            "mem_write_u64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::U64], span);
                return Type::Unit;
            }
            "mem_read_u8" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "mem_write_u8" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "mem_copy_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                return Type::Unit;
            }
            "mem_zero_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Unit;
            }
            // Isolated OS / io_uring / epoll / kqueue / mmap / splice intrinsics
            // (used exclusively by std/sys/ modules)
            other if other.starts_with("eco_") => {
                if let Some(ret_ty) = self.check_eco_builtin(other, args, span) {
                    return ret_ty;
                }
            }
            "sys_platform_id" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_args_count" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_arg_ptr" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::U64;
            }
            "sys_arg_len" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_uring_disabled_by_env" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sys_open_bytes" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_open_temp" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_unlink_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_close" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_file_size" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_ftruncate" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::I64;
            }
            "sys_pread" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_pwrite" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_read" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_write" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_readv" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_writev" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_pipe_create" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_socketpair_create" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::Bool], span);
                return Type::I64;
            }
            "sys_splice" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_mmap_ro" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64, Type::I64], span);
                return Type::U64;
            }
            "sys_munmap" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_last_errno" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_monotonic_ns" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_random_u64" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::U64;
            }
            "sys_uring_probe" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sys_uring_create" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::U64;
            }
            "sys_uring_destroy" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_register_buffers" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::U64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_unregister_buffers" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_prep_nop" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "sys_uring_prep_read" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_write" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_readv" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_writev" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_read_fixed" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_write_fixed" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_submit" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_submit_and_wait" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_uring_wait_cqe" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "sys_uring_peek_cqe" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "sys_poll_create" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_poll_close" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_poll_add" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_poll_mod" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_poll_del" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::I64;
            }
            "sys_poll_wait" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            // Stackless async/await & function pointer intrinsics
            "yield_now" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Struct("__YieldNow".to_string());
            }
            "block_on" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`block_on` expects 1 future argument, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let fut_ty = self.check_expr(&args[0], None);
                match &fut_ty {
                    Type::Struct(s) if s == "__YieldNow" => return Type::Unit,
                    Type::Struct(s) if s.starts_with("__AsyncFrame_") => {
                        let target_fn = &s["__AsyncFrame_".len()..];
                        return self
                            .functions
                            .get(target_fn)
                            .map(|sig| sig.return_type.clone())
                            .unwrap_or(Type::Unit);
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0262",
                            format!("`block_on` expects an async Future, found `{}`", other),
                            args[0].span,
                        ));
                        return Type::Unit;
                    }
                }
            }
            "async_frame_size" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`async_frame_size` expects 1 async fn name, found {}", args.len()),
                        span,
                    ));
                    return Type::I64;
                }
                match &args[0].kind {
                    ExprKind::Ident(fn_name) => {
                        match self.functions.get(fn_name) {
                            Some(sig) if sig.is_async => {}
                            Some(_) => {
                                self.errors.push(Diagnostic::error(
                                    "E0263",
                                    format!("`{}` is not an `async fn`", fn_name),
                                    args[0].span,
                                ));
                            }
                            None => {
                                self.errors.push(Diagnostic::error(
                                    "E0227",
                                    format!("undefined async function `{}`", fn_name),
                                    args[0].span,
                                ));
                            }
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            "`async_frame_size` expects an `async fn` identifier",
                            args[0].span,
                        ));
                    }
                }
                return Type::I64;
            }
            "fn_addr" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`fn_addr` expects 1 function name, found {}", args.len()),
                        span,
                    ));
                    return Type::U64;
                }
                match &args[0].kind {
                    ExprKind::Ident(fn_name) => {
                        if let Some(sig) = self.functions.get(fn_name) {
                            if sig.is_async {
                                self.errors.push(Diagnostic::error(
                                    "E0264",
                                    format!("cannot take raw `fn_addr` of async fn `{}` directly", fn_name),
                                    args[0].span,
                                ));
                            }
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0227",
                                format!("undefined function `{}` in `fn_addr`", fn_name),
                                args[0].span,
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            "`fn_addr` expects a function identifier",
                            args[0].span,
                        ));
                    }
                }
                return Type::U64;
            }
            "spawn_scoped" | "spawn_detached" => {
                let is_scoped = callee == "spawn_scoped";
                if is_scoped && self.scope_depth == 0 {
                    self.errors.push(
                        Diagnostic::error(
                            "E0603",
                            "`spawn_scoped` can only be called inside a structured `scope { ... }` block",
                            span,
                        )
                        .with_note(
                            "wrap the task spawns in `scope { ... }` so all child tasks are joined before borrowed data is dropped, or use `spawn_detached` for owned `Send` tasks",
                            None,
                        ),
                    );
                }
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 2 arguments (worker_fn, arg), found {}", callee, args.len()),
                        span,
                    ));
                    for a in args {
                        self.check_expr(a, None);
                    }
                    return Type::Unit;
                }
                let expected_param_ty = match &args[0].kind {
                    ExprKind::Ident(fn_name) => {
                        if let Some(sig) = self.functions.get(fn_name) {
                            if sig.is_async {
                                self.errors.push(Diagnostic::error(
                                    "E0264",
                                    format!("cannot spawn async fn `{}` directly with `{}`", fn_name, callee),
                                    args[0].span,
                                ));
                                None
                            } else if sig.params.len() != 1 {
                                self.errors.push(Diagnostic::error(
                                    "E0225",
                                    format!(
                                        "worker function `{}` passed to `{}` must take exactly 1 parameter, found {}",
                                        fn_name, callee, sig.params.len()
                                    ),
                                    args[0].span,
                                ));
                                None
                            } else {
                                Some(sig.params[0].2.clone())
                            }
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0227",
                                format!("undefined worker function `{}` in `{}`", fn_name, callee),
                                args[0].span,
                            ));
                            None
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects a worker function identifier as its first argument", callee),
                            args[0].span,
                        ));
                        None
                    }
                };
                let actual_arg_ty = self.check_expr(&args[1], expected_param_ty.as_ref());
                if let Some(ref exp_ty) = expected_param_ty {
                    if !actual_arg_ty.is_error() && !exp_ty.is_error() && &actual_arg_ty != exp_ty {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch in `{}`: worker expects `{}`, found `{}`",
                                callee, exp_ty, actual_arg_ty
                            ),
                            args[1].span,
                        ));
                    }
                }
                if self.check_concurrency_bounds && !actual_arg_ty.is_error() {
                    let check_res = match &actual_arg_ty {
                        Type::Ref {
                            mutable: false,
                            inner,
                        } => check_type_sync(inner, self.structs, self.trait_impls),
                        _ => check_type_send(&actual_arg_ty, self.structs, self.trait_impls),
                    };
                    if let Err(violation) = check_res {
                        self.errors.push(build_trait_violation_diagnostic(
                            callee,
                            &actual_arg_ty,
                            &violation,
                            args[1].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "chan_send" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`chan_send` expects 2 arguments (channel, value), found {}", args.len()),
                        span,
                    ));
                    for a in args {
                        self.check_expr(a, None);
                    }
                    return Type::I64;
                }
                let ch_ty = self.check_expr(&args[0], None);
                let ch_ok = matches!(&ch_ty, Type::U64 | Type::Error)
                    || matches!(&ch_ty, Type::Struct(n) if n == "Channel")
                    || matches!(&ch_ty, Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Struct(n) if n == "Channel"));
                if !ch_ok {
                    self.errors.push(Diagnostic::error(
                        "E0226",
                        format!("`chan_send` expects `&Channel` or `u64` channel handle, found `{}`", ch_ty),
                        args[0].span,
                    ));
                }
                let val_ty = self.check_expr(&args[1], None);
                if self.check_concurrency_bounds && !val_ty.is_error() {
                    if let Err(violation) = check_type_send(&val_ty, self.structs, self.trait_impls) {
                        self.errors.push(build_trait_violation_diagnostic(
                            "chan_send",
                            &val_ty,
                            &violation,
                            args[1].span,
                        ));
                    }
                }
                return Type::I64;
            }
            // Isolated std/sync atomic, mutex, rwlock, barrier, semaphore, latch, channel, scope intrinsics
            "sync_cache_line_size" | "sync_hw_concurrency" | "task_rt_monotonic_ns" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sync_scope_enter" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::U64;
            }
            "sync_cpu_relax" | "sync_thread_yield" | "task_rt_yield_now" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Unit;
            }
            "sync_sleep_ns" | "sync_atomic_fence" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::Unit;
            }
            "sync_atomic_create" | "sync_mutex_create" | "sync_rwlock_create"
            | "sync_barrier_create" | "sync_sem_create" | "sync_latch_create"
            | "sync_chan_bounded_create" | "task_rt_create" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::U64;
            }
            "sync_chan_unbounded_create" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::U64;
            }
            "sync_atomic_destroy" | "sync_mutex_destroy" | "sync_mutex_lock"
            | "sync_mutex_unlock" | "sync_rwlock_destroy" | "sync_rwlock_read_lock"
            | "sync_rwlock_write_lock" | "sync_rwlock_unlock" | "sync_scope_join"
            | "sync_barrier_destroy" | "sync_sem_destroy" | "sync_sem_acquire"
            | "sync_latch_destroy" | "sync_latch_count_down" | "sync_latch_wait"
            | "sync_chan_destroy" | "sync_chan_close" | "task_rt_destroy"
            | "task_rt_cancel" | "task_rt_handle_destroy"
            | "task_rt_cancel_token_cancel" | "task_rt_cancel_token_destroy" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::Unit;
            }
            "sync_atomic_load" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sync_atomic_store" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "sync_atomic_fetch_add" | "sync_atomic_fetch_sub" | "sync_atomic_swap"
            | "sync_atomic_fetch_and" | "sync_atomic_fetch_or" | "sync_atomic_fetch_xor" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::I64;
            }
            "sync_atomic_cas" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64, Type::I64],
                    span,
                );
                return Type::Bool;
            }
            "sync_mutex_try_lock" | "sync_rwlock_try_read_lock" | "sync_rwlock_try_write_lock"
            | "sync_barrier_wait" | "sync_sem_try_acquire" | "sync_latch_try_wait"
            | "sync_chan_is_closed" | "task_rt_is_cancelled"
            | "task_rt_cancel_token_is_cancelled" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::Bool;
            }
            "task_rt_current_cancelled" | "task_rt_coop_tick" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sync_mutex_get" | "sync_rwlock_get" => {
                if self.unsafe_depth == 0 {
                    self.errors.push(
                        Diagnostic::error(
                            "E0402",
                            format!(
                                // SAFETY-REVIEW: diagnostic string literal explaining unsafe context requirement
                                "call to unsafe intrinsic `{}` requires an `unsafe` block or `unsafe fn`",
                                callee
                            ),
                            span,
                        )
                        .with_note(
                            "raw lockless mutex/rwlock accessors do not verify lock ownership; use `MutexGuard`, `RwLockReadGuard`, or `RwLockWriteGuard` in safe code",
                            None,
                        ),
                    );
                }
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sync_mutex_set" | "sync_rwlock_set" => {
                if self.unsafe_depth == 0 {
                    self.errors.push(
                        Diagnostic::error(
                            "E0402",
                            format!(
                                // SAFETY-REVIEW: diagnostic string literal explaining unsafe context requirement
                                "call to unsafe intrinsic `{}` requires an `unsafe` block or `unsafe fn`",
                                callee
                            ),
                            span,
                        )
                        .with_note(
                            "raw lockless mutex/rwlock accessors do not verify lock ownership; use `MutexGuard` or `RwLockWriteGuard` in safe code",
                            None,
                        ),
                    );
                }
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Unit;
            }
            "sync_sem_available" | "sync_latch_count"
            | "sync_chan_len" | "task_rt_worker_count" | "task_rt_steal_count"
            | "task_rt_join" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sync_sem_release" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Unit;
            }
            "sync_chan_send" | "sync_chan_try_send" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sync_chan_recv" | "sync_chan_try_recv" | "task_rt_try_join" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "task_rt_cancel_token_create" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::U64;
            }
            "task_rt_spawn" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::U64], span);
                return Type::U64;
            }
            "task_rt_spawn_with_cancel" | "task_rt_spawn_poll" | "task_rt_spawn_blocking" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::U64, Type::U64],
                    span,
                );
                return Type::U64;
            }
            _ => {}
        }

        if let Some(var_ty) = self.lookup(callee) {
            if let Type::FnPtr { params, ret } = var_ty {
                if args.len() != params.len() {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!(
                            "function pointer `{}` expects {} argument(s), found {}",
                            callee,
                            params.len(),
                            args.len()
                        ),
                        span,
                    ));
                }
                for (a, expected_ty) in args.iter().zip(params.iter()) {
                    let actual_ty = self.check_expr(a, Some(expected_ty));
                    let str_to_cstr = actual_ty == Type::Str
                        && matches!(expected_ty, Type::RawPtr { mutable: false, inner } if **inner == Type::U8);
                    if actual_ty != *expected_ty
                        && !str_to_cstr
                        && actual_ty != Type::Error
                        && *expected_ty != Type::Error
                    {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch in call to `{}`: expected `{}`, found `{}`",
                                callee, expected_ty, actual_ty
                            ),
                            a.span,
                        ));
                    }
                }
                for a in args.iter().skip(params.len()) {
                    self.check_expr(a, None);
                }
                return *ret;
            }
            if let Type::Struct(ref env_name) = var_ty {
                let call_fn = format!("{}__call", env_name);
                if let Some(sig) = self.functions.get(&call_fn).cloned() {
                    let expected_params = if sig.params.len() > 1 {
                        &sig.params[1..]
                    } else {
                        &[]
                    };
                    if args.len() != expected_params.len() {
                        self.errors.push(Diagnostic::error(
                            "E0225",
                            format!(
                                "closure `{}` expects {} argument(s), found {}",
                                callee,
                                expected_params.len(),
                                args.len()
                            ),
                            span,
                        ));
                    }
                    for (a, (_, _, expected_ty)) in args.iter().zip(expected_params.iter()) {
                        let actual_ty = self.check_expr(a, Some(expected_ty));
                        if actual_ty != *expected_ty
                            && actual_ty != Type::Error
                            && *expected_ty != Type::Error
                        {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "closure argument mismatch: expected `{}`, found `{}`",
                                    expected_ty, actual_ty
                                ),
                                a.span,
                            ));
                        }
                    }
                    for a in args.iter().skip(expected_params.len()) {
                        self.check_expr(a, None);
                    }
                    return sig.return_type;
                }
            }
        }

        let Some(sig) = self.functions.get(callee) else {
            let candidates = self
                .functions
                .keys()
                .map(|s| s.as_str())
                .chain(COMMON_BUILTIN_NAMES.iter().copied());
            let suggestions = suggest_near_names(callee, candidates, 3);
            let callee_span = Span::new(span.start, (span.start + callee.len()).min(span.end));
            let mut diag = Diagnostic::error(
                "E0227",
                format!("undefined function `{}`", callee),
                callee_span,
            )
            .with_primary_label("not found in this scope");
            if let Some(note) = format_suggestion_note(&suggestions) {
                diag = diag.with_note(note, None);
            }
            if let Some(best) = suggestions.first() {
                diag = diag.with_fix(DiagnosticFix::new(
                    format!("replace with `{}`", best),
                    callee_span,
                    best.clone(),
                    FixApplicability::MaybeIncorrect,
                ));
            }
            self.errors.push(diag);
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Error;
        };

        if sig.is_extern && self.unsafe_depth == 0 {
            self.errors.push(
                Diagnostic::error(
                    "E0403",
                    format!(
                        "call to extern FFI function `{}` requires an `unsafe` block or `unsafe fn`",
                        callee
                    ),
                    span,
                )
                .with_note(
                    "foreign functions cannot be verified by the Ichor compiler",
                    Some(sig.span),
                ),
            );
        } else if sig.is_unsafe && self.unsafe_depth == 0 {
            self.errors.push(
                Diagnostic::error(
                    "E0402",
                    format!(
                        "call to unsafe function `{}` requires an `unsafe` block or `unsafe fn`",
                        callee
                    ),
                    span,
                )
                .with_note(
                    "caller must uphold the function's safety invariants inside `unsafe`",
                    Some(sig.span),
                ),
            );
        }

        if args.len() != sig.params.len() {
            self.errors.push(Diagnostic::error(
                "E0225",
                format!(
                    "function `{}` expects {} arguments, found {}",
                    callee,
                    sig.params.len(),
                    args.len()
                ),
                span,
            ));
        }

        for (arg, (_, _, expected_ty)) in args.iter().zip(sig.params.iter()) {
            let actual = self.check_expr(arg, Some(expected_ty));
            let str_to_cstr = actual == Type::Str
                && matches!(expected_ty, Type::RawPtr { mutable: false, inner } if **inner == Type::U8);
            if !actual.is_error() && !expected_ty.is_error() && &actual != expected_ty && !str_to_cstr {
                self.errors.push(
                    Diagnostic::error(
                        "E0226",
                        format!(
                            "argument type mismatch in call to `{}`: expected `{}`, found `{}`",
                            callee, expected_ty, actual
                        ),
                        arg.span,
                    )
                    .with_primary_label(format!("expected `{}`, found `{}`", expected_ty, actual))
                    .with_secondary_span(sig.span, format!("function `{}` defined here", callee)),
                );
            }
        }

        if sig.is_async {
            Type::Struct(format!("__AsyncFrame_{}", sig.name))
        } else {
            sig.return_type.clone()
        }
    }

    fn check_builtin_args(
        &mut self,
        callee: &str,
        args: &[Expr],
        expected: &[Type],
        span: Span,
    ) {
        if args.len() != expected.len() {
            self.errors.push(Diagnostic::error(
                "E0225",
                format!(
                    "`{}` expects {} argument(s), found {}",
                    callee,
                    expected.len(),
                    args.len()
                ),
                span,
            ));
            for a in args {
                self.check_expr(a, None);
            }
            return;
        }
        for (arg, exp) in args.iter().zip(expected.iter()) {
            let actual = self.check_expr(arg, Some(exp));
            if !actual.is_error() && !exp.is_error() && &actual != exp {
                self.errors.push(Diagnostic::error(
                    "E0226",
                    format!(
                        "`{}` expects `{}`, found `{}`",
                        callee, exp, actual
                    ),
                    arg.span,
                ));
            }
        }
    }

    fn resolve_enum_name_for_variant(
        &self,
        enum_name: &str,
        variant: &str,
        expected: Option<&Type>,
    ) -> Option<String> {
        if !enum_name.is_empty() && self.enums.contains_key(enum_name) {
            return Some(enum_name.to_string());
        }
        if let Some(Type::Enum(en)) = expected {
            if let Some(einfo) = self.enums.get(en) {
                if einfo.variants.iter().any(|v| v.name == variant) {
                    if enum_name.is_empty()
                        || en == enum_name
                        || en.starts_with(&format!("{}__", enum_name))
                    {
                        return Some(en.clone());
                    }
                }
            }
        }
        // Fallback: search for a unique or matching enum with this variant
        let prefix = if enum_name.is_empty() {
            None
        } else {
            Some(format!("{}__", enum_name))
        };
        for (k, info) in self.enums {
            if let Some(ref p) = prefix {
                if !k.starts_with(p) {
                    continue;
                }
            }
            if info.variants.iter().any(|v| v.name == variant) {
                return Some(k.clone());
            }
        }
        None
    }

    fn check_enum_variant(
        &mut self,
        enum_name: &str,
        variant: &str,
        args: &EnumVariantInit,
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let Some(resolved_enum) = self.resolve_enum_name_for_variant(enum_name, variant, expected)
        else {
            self.errors.push(Diagnostic::error(
                "E0216",
                format!(
                    "unknown enum or variant `{}::{}`",
                    if enum_name.is_empty() { "_" } else { enum_name },
                    variant
                ),
                span,
            ));
            return Type::Error;
        };
        let Some(einfo) = self.enums.get(&resolved_enum) else {
            return Type::Error;
        };
        let Some(vinfo) = einfo.variants.iter().find(|v| v.name == variant) else {
            self.errors.push(Diagnostic::error(
                "E0219",
                format!("enum `{}` has no variant `{}`", resolved_enum, variant),
                span,
            ));
            return Type::Error;
        };
        match args {
            EnumVariantInit::Unit => {
                if !vinfo.fields.is_empty() {
                    self.errors.push(Diagnostic::error(
                        "E0217",
                        format!(
                            "variant `{}::{}` expects {} field(s), found 0",
                            resolved_enum,
                            variant,
                            vinfo.fields.len()
                        ),
                        span,
                    ));
                }
            }
            EnumVariantInit::Tuple(exprs) => {
                if exprs.len() != vinfo.fields.len() {
                    self.errors.push(Diagnostic::error(
                        "E0217",
                        format!(
                            "variant `{}::{}` expects {} argument(s), found {}",
                            resolved_enum,
                            variant,
                            vinfo.fields.len(),
                            exprs.len()
                        ),
                        span,
                    ));
                }
                for (e, (_, exp_ty)) in exprs.iter().zip(vinfo.fields.iter()) {
                    let act = self.check_expr(e, Some(exp_ty));
                    if !act.is_error() && !exp_ty.is_error() && &act != exp_ty {
                        self.errors.push(Diagnostic::error(
                            "E0218",
                            format!(
                                "variant `{}::{}` expects `{}`, found `{}`",
                                resolved_enum, variant, exp_ty, act
                            ),
                            e.span,
                        ));
                    }
                }
            }
            EnumVariantInit::Struct(fields) => {
                if fields.len() != vinfo.fields.len() {
                    self.errors.push(Diagnostic::error(
                        "E0217",
                        format!(
                            "variant `{}::{}` expects {} field(s), found {}",
                            resolved_enum,
                            variant,
                            vinfo.fields.len(),
                            fields.len()
                        ),
                        span,
                    ));
                }
                for (fname, fexpr) in fields {
                    if let Some((_, exp_ty)) = vinfo.fields.iter().find(|(n, _)| n == fname) {
                        let act = self.check_expr(fexpr, Some(exp_ty));
                        if !act.is_error() && !exp_ty.is_error() && &act != exp_ty {
                            self.errors.push(Diagnostic::error(
                                "E0218",
                                format!(
                                    "field `{}` of `{}::{}` expects `{}`, found `{}`",
                                    fname, resolved_enum, variant, exp_ty, act
                                ),
                                fexpr.span,
                            ));
                        }
                    } else {
                        self.errors.push(Diagnostic::error(
                            "E0219",
                            format!(
                                "variant `{}::{}` has no field `{}`",
                                resolved_enum, variant, fname
                            ),
                            fexpr.span,
                        ));
                    }
                }
            }
        }
        Type::Enum(resolved_enum)
    }

    fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        expected: Option<&Type>,
        span: Span,
    ) -> Type {
        let scrut_ty = self.check_expr(scrutinee, None);
        let mut covered_variants: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut covered_bools = (false, false);
        let mut has_wildcard = false;
        let mut result_ty: Option<Type> = expected.cloned();

        for arm in arms {
            self.scopes.push(HashMap::new());
            self.check_pattern(&arm.pattern, &scrut_ty);
            if let Some(guard) = &arm.guard {
                let gty = self.check_expr(guard, Some(&Type::Bool));
                if !gty.is_error() && gty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0207",
                        format!("match guard must be `bool`, found `{}`", gty),
                        guard.span,
                    ));
                }
            } else {
                Self::record_pattern_coverage(
                    &arm.pattern,
                    &scrut_ty,
                    self.enums,
                    &mut has_wildcard,
                    &mut covered_bools,
                    &mut covered_variants,
                );
            }
            let arm_ty = self.check_expr(&arm.body, result_ty.as_ref());
            self.scopes.pop();
            if let Some(ref exp) = result_ty {
                if !arm_ty.is_error() && !exp.is_error() && &arm_ty != exp {
                    self.errors.push(Diagnostic::error(
                        "E0241",
                        format!(
                            "match arm type mismatch: expected `{}`, found `{}`",
                            exp, arm_ty
                        ),
                        arm.body.span,
                    ));
                }
            } else if !arm_ty.is_error() {
                result_ty = Some(arm_ty);
            }
        }

        // Exhaustiveness check
        if !has_wildcard && !scrut_ty.is_error() {
            match &scrut_ty {
                Type::Enum(en) => {
                    if let Some(einfo) = self.enums.get(en) {
                        let missing: Vec<&str> = einfo
                            .variants
                            .iter()
                            .filter(|v| !covered_variants.contains(&v.name))
                            .map(|v| v.name.as_str())
                            .collect();
                        if !missing.is_empty() {
                            self.errors.push(
                                Diagnostic::error(
                                    "E0240",
                                    format!(
                                        "non-exhaustive `match` on enum `{}`: missing variant(s) {}",
                                        en,
                                        missing
                                            .iter()
                                            .map(|m| format!("`{}`", m))
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    ),
                                    span,
                                )
                                .with_note(
                                    "add match arms for the missing variants or a wildcard `_ => ...` arm",
                                    None,
                                ),
                            );
                        }
                    }
                }
                Type::Bool => {
                    if !(covered_bools.0 && covered_bools.1) {
                        self.errors.push(Diagnostic::error(
                            "E0240",
                            "non-exhaustive `match` on `bool`: cover both `true` and `false` or add `_ => ...`",
                            span,
                        ));
                    }
                }
                _ => {
                    self.errors.push(Diagnostic::error(
                        "E0240",
                        format!(
                            "non-exhaustive `match` on `{}`: add a wildcard `_ => ...` arm",
                            scrut_ty
                        ),
                        span,
                    ));
                }
            }
        }

        result_ty.unwrap_or(Type::Unit)
    }

    fn record_pattern_coverage(
        pat: &Pattern,
        scrut_ty: &Type,
        enums: &HashMap<String, EnumInfo>,
        has_wildcard: &mut bool,
        covered_bools: &mut (bool, bool),
        covered_variants: &mut std::collections::HashSet<String>,
    ) {
        match pat {
            Pattern::Wildcard(_) => *has_wildcard = true,
            Pattern::Ident { name, .. } => {
                if let Type::Enum(en) = scrut_ty {
                    if let Some(einfo) = enums.get(en) {
                        if einfo
                            .variants
                            .iter()
                            .any(|v| v.name == *name && v.fields.is_empty())
                        {
                            covered_variants.insert(name.clone());
                            return;
                        }
                    }
                }
                *has_wildcard = true;
            }
            Pattern::BoolLit(true, _) => covered_bools.0 = true,
            Pattern::BoolLit(false, _) => covered_bools.1 = true,
            Pattern::Variant { variant, .. } => {
                covered_variants.insert(variant.clone());
            }
            Pattern::Or(pats, _) => {
                for p in pats {
                    Self::record_pattern_coverage(
                        p,
                        scrut_ty,
                        enums,
                        has_wildcard,
                        covered_bools,
                        covered_variants,
                    );
                }
            }
            _ => {}
        }
    }

    fn check_pattern(&mut self, pat: &Pattern, scrut_ty: &Type) {
        if scrut_ty.is_error() {
            return;
        }
        match pat {
            Pattern::Wildcard(_) => {}
            Pattern::Ident { name, .. } => {
                // Check if `name` is actually a unit variant of the scrutinee enum (e.g. `None`)
                if let Type::Enum(en) = scrut_ty {
                    if let Some(einfo) = self.enums.get(en) {
                        if einfo
                            .variants
                            .iter()
                            .any(|v| v.name == *name && v.fields.is_empty())
                        {
                            return;
                        }
                    }
                }
                self.insert(name.clone(), scrut_ty.clone());
            }
            Pattern::IntLit(_, span) => {
                if !scrut_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0242",
                        format!("integer pattern cannot match type `{}`", scrut_ty),
                        *span,
                    ));
                }
            }
            Pattern::BoolLit(_, span) => {
                if *scrut_ty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0242",
                        format!("boolean pattern cannot match type `{}`", scrut_ty),
                        *span,
                    ));
                }
            }
            Pattern::StringLit(_, span) => {
                if *scrut_ty != Type::Str {
                    self.errors.push(Diagnostic::error(
                        "E0242",
                        format!("string pattern cannot match type `{}`", scrut_ty),
                        *span,
                    ));
                }
            }
            Pattern::Or(pats, _) => {
                for p in pats {
                    self.check_pattern(p, scrut_ty);
                }
            }
            Pattern::Variant {
                enum_name,
                variant,
                subpatterns,
                span,
            } => {
                let Type::Enum(en) = scrut_ty else {
                    self.errors.push(Diagnostic::error(
                        "E0242",
                        format!(
                            "enum variant pattern `{}` cannot match non-enum type `{}`",
                            variant, scrut_ty
                        ),
                        *span,
                    ));
                    return;
                };
                if let Some(ref explicit_en) = enum_name {
                    if en != explicit_en && !en.starts_with(&format!("{}__", explicit_en)) {
                        self.errors.push(Diagnostic::error(
                            "E0242",
                            format!(
                                "pattern enum `{}` does not match scrutinee enum `{}`",
                                explicit_en, en
                            ),
                            *span,
                        ));
                    }
                }
                let Some(einfo) = self.enums.get(en) else {
                    return;
                };
                let Some(vinfo) = einfo.variants.iter().find(|v| v.name == *variant) else {
                    self.errors.push(Diagnostic::error(
                        "E0219",
                        format!("enum `{}` has no variant `{}`", en, variant),
                        *span,
                    ));
                    return;
                };
                if !subpatterns.is_empty() && subpatterns.len() != vinfo.fields.len() {
                    self.errors.push(Diagnostic::error(
                        "E0217",
                        format!(
                            "variant `{}::{}` has {} field(s), pattern binds {}",
                            en,
                            variant,
                            vinfo.fields.len(),
                            subpatterns.len()
                        ),
                        *span,
                    ));
                }
                for (sp, (_, fty)) in subpatterns.iter().zip(vinfo.fields.iter()) {
                    self.check_pattern(sp, fty);
                }
            }
        }
    }

    fn check_try(&mut self, inner: &Expr, span: Span) -> Type {
        let inner_ty = self.check_expr(inner, None);
        if inner_ty.is_error() {
            return Type::Error;
        }
        let Type::Enum(ref ename) = inner_ty else {
            self.errors.push(Diagnostic::error(
                "E0245",
                format!(
                    "the `?` operator can only be applied to `Option` or `Result`, found `{}`",
                    inner_ty
                ),
                span,
            ));
            return Type::Error;
        };
        let Some(einfo) = self.enums.get(ename) else {
            return Type::Error;
        };
        let is_result = einfo.variants.iter().any(|v| v.name == "Ok")
            && einfo.variants.iter().any(|v| v.name == "Err");
        let is_option = einfo.variants.iter().any(|v| v.name == "Some")
            && einfo.variants.iter().any(|v| v.name == "None");
        if is_result {
            let ok_ty = einfo
                .variants
                .iter()
                .find(|v| v.name == "Ok")
                .and_then(|v| v.fields.first())
                .map(|(_, t)| t.clone())
                .unwrap_or(Type::Unit);
            let err_ty = einfo
                .variants
                .iter()
                .find(|v| v.name == "Err")
                .and_then(|v| v.fields.first())
                .map(|(_, t)| t.clone())
                .unwrap_or(Type::Unit);
            let mut compat = false;
            if let Type::Enum(ref ret_en) = self.expected_return {
                if let Some(ret_info) = self.enums.get(ret_en) {
                    if let Some(ret_err_v) = ret_info.variants.iter().find(|v| v.name == "Err") {
                        let ret_err_ty = ret_err_v
                            .fields
                            .first()
                            .map(|(_, t)| t.clone())
                            .unwrap_or(Type::Unit);
                        if ret_err_ty == err_ty {
                            compat = true;
                        }
                    }
                }
            }
            if !compat {
                self.errors.push(Diagnostic::error(
                    "E0245",
                    format!(
                        "`?` cannot propagate error `{}` in function returning `{}`",
                        err_ty, self.expected_return
                    ),
                    span,
                ));
            }
            ok_ty
        } else if is_option {
            let some_ty = einfo
                .variants
                .iter()
                .find(|v| v.name == "Some")
                .and_then(|v| v.fields.first())
                .map(|(_, t)| t.clone())
                .unwrap_or(Type::Unit);
            let compat = matches!(&self.expected_return, Type::Enum(ret_en) if self
                .enums
                .get(ret_en)
                .map(|i| i.variants.iter().any(|v| v.name == "None"))
                .unwrap_or(false));
            if !compat {
                self.errors.push(Diagnostic::error(
                    "E0245",
                    format!(
                        "`?` on `Option` requires enclosing function to return `Option<...>`, found `{}`",
                        self.expected_return
                    ),
                    span,
                ));
            }
            some_ty
        } else {
            self.errors.push(Diagnostic::error(
                "E0245",
                format!(
                    "the `?` operator can only be applied to `Option` or `Result`, found `{}`",
                    inner_ty
                ),
                span,
            ));
            Type::Error
        }
    }

    fn type_method_prefix(ty: &Type) -> Option<String> {
        match ty {
            Type::Struct(n) | Type::Enum(n) => Some(n.clone()),
            Type::Ref { inner, .. } | Type::Box(inner) => Self::type_method_prefix(inner),
            Type::Str => Some("str".to_string()),
            Type::I64 => Some("i64".to_string()),
            Type::U64 => Some("u64".to_string()),
            Type::I32 => Some("i32".to_string()),
            Type::U32 => Some("u32".to_string()),
            Type::F64 => Some("f64".to_string()),
            Type::F32 => Some("f32".to_string()),
            Type::Bool => Some("bool".to_string()),
            _ => None,
        }
    }

    fn check_method_call(
        &mut self,
        expr_id: usize,
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        span: Span,
    ) -> Type {
        let recv_ty = self.check_expr(receiver, None);
        if recv_ty.is_error() {
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Error;
        }
        let Some(prefix) = Self::type_method_prefix(&recv_ty) else {
            self.errors.push(Diagnostic::error(
                "E0227",
                format!("no method named `{}` found for type `{}`", method, recv_ty),
                span,
            ));
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Error;
        };
        let mangled = format!("{}__{}", prefix, method);
        let Some(sig) = self.functions.get(&mangled) else {
            self.errors.push(Diagnostic::error(
                "E0227",
                format!("no method named `{}` found for type `{}`", method, recv_ty),
                span,
            ));
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Error;
        };
        if sig.params.is_empty() {
            self.errors.push(Diagnostic::error(
                "E0225",
                format!("associated function `{}::{}` does not take `self`", prefix, method),
                span,
            ));
            return Type::Error;
        }
        let self_param_ty = &sig.params[0].2;
        let autoref = match (self_param_ty, &recv_ty) {
            (Type::Ref { mutable: false, .. }, Type::Ref { .. }) => None,
            (Type::Ref { mutable: true, .. }, Type::Ref { mutable: true, .. }) => None,
            (Type::Ref { mutable, .. }, _) => Some(*mutable),
            _ => None,
        };
        self.method_resolutions
            .insert(expr_id, (mangled.clone(), autoref));

        let expected_args = &sig.params[1..];
        if args.len() != expected_args.len() {
            self.errors.push(Diagnostic::error(
                "E0225",
                format!(
                    "method `{}` expects {} argument(s), found {}",
                    method,
                    expected_args.len(),
                    args.len()
                ),
                span,
            ));
        }
        for (arg, (_, _, exp_ty)) in args.iter().zip(expected_args.iter()) {
            let act = self.check_expr(arg, Some(exp_ty));
            if !act.is_error() && !exp_ty.is_error() && &act != exp_ty {
                self.errors.push(Diagnostic::error(
                    "E0226",
                    format!(
                        "argument type mismatch in method `{}`: expected `{}`, found `{}`",
                        method, exp_ty, act
                    ),
                    arg.span,
                ));
            }
        }
        sig.return_type.clone()
    }

    fn check_call_expr(
        &mut self,
        expr_id: usize,
        callee: &Expr,
        args: &[Expr],
        span: Span,
    ) -> Type {
        let callee_ty = self.check_expr(callee, None);
        if callee_ty.is_error() {
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Error;
        }
        match callee_ty {
            Type::FnPtr { params, ret } => {
                if args.len() != params.len() {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!(
                            "function value expects {} argument(s), found {}",
                            params.len(),
                            args.len()
                        ),
                        span,
                    ));
                }
                for (arg, exp_ty) in args.iter().zip(params.iter()) {
                    let act = self.check_expr(arg, Some(exp_ty));
                    if !act.is_error() && !exp_ty.is_error() && &act != exp_ty {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch: expected `{}`, found `{}`",
                                exp_ty, act
                            ),
                            arg.span,
                        ));
                    }
                }
                *ret
            }
            Type::Struct(sname) => {
                let call_fn = format!("{}__call", sname);
                if let Some(sig) = self.functions.get(&call_fn) {
                    let autoref = match sig.params.first().map(|(_, _, t)| t) {
                        Some(Type::Ref { mutable, .. }) => Some(*mutable),
                        _ => None,
                    };
                    self.method_resolutions.insert(expr_id, (call_fn, autoref));
                    let expected_args = if sig.params.is_empty() {
                        &[][..]
                    } else {
                        &sig.params[1..]
                    };
                    if args.len() != expected_args.len() {
                        self.errors.push(Diagnostic::error(
                            "E0225",
                            format!(
                                "closure expects {} argument(s), found {}",
                                expected_args.len(),
                                args.len()
                            ),
                            span,
                        ));
                    }
                    for (arg, (_, _, exp_ty)) in args.iter().zip(expected_args.iter()) {
                        let act = self.check_expr(arg, Some(exp_ty));
                        if !act.is_error() && !exp_ty.is_error() && &act != exp_ty {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "closure argument mismatch: expected `{}`, found `{}`",
                                    exp_ty, act
                                ),
                                arg.span,
                            ));
                        }
                    }
                    sig.return_type.clone()
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0227",
                        format!("value of type `{}` is not callable", sname),
                        span,
                    ));
                    for a in args {
                        self.check_expr(a, None);
                    }
                    Type::Error
                }
            }
            other => {
                self.errors.push(Diagnostic::error(
                    "E0227",
                    format!("value of type `{}` is not callable", other),
                    span,
                ));
                for a in args {
                    self.check_expr(a, None);
                }
                Type::Error
            }
        }
    }
}

fn block_has_error_stmt(block: &Block) -> bool {
    block.stmts.iter().any(|s| matches!(s.kind, StmtKind::Error))
}

fn block_always_returns(block: &Block) -> bool {
    if block.tail_expr.is_some() {
        return true;
    }
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Return(_) => return true,
            StmtKind::Expr(e) => match &e.kind {
                ExprKind::UnsafeBlock(b) | ExprKind::BlockExpr(b) => {
                    if block_always_returns(b) {
                        return true;
                    }
                }
                ExprKind::IfExpr {
                    then_block,
                    else_block: Some(eb),
                    ..
                } => {
                    if block_always_returns(then_block) && block_always_returns(eb) {
                        return true;
                    }
                }
                _ => {}
            },
            StmtKind::If {
                then_block,
                else_block: Some(eb),
                ..
            } => {
                if block_always_returns(then_block) && block_always_returns(eb) {
                    return true;
                }
            }
            StmtKind::Scope { body } => {
                if block_always_returns(body) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
