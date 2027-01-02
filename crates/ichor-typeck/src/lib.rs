use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;

use ichor_ast::*;
use ichor_span::{
    format_suggestion_note, suggest_near_names, Diagnostic, DiagnosticFix, FixApplicability, Span,
};

pub mod concurrency;
pub mod const_eval;
mod exhaustiveness;
pub mod lower;
mod eco_builtins;
pub use concurrency::{
    build_trait_violation_diagnostic, check_type_send, check_type_sync, ConcurrencyCtx,
    TraitImplInfo, TraitViolation,
};
pub use const_eval::{eval_const_expr, ConstEvalError, ConstValue};
pub use lower::{
    lower_high_level_program, lower_module_with_env, mangle_type_expr, program_needs_lowering,
    ExternalLoweringEnv, ModuleLoweringOutput,
};

const PRIMITIVE_TYPE_NAMES: &[&str] = &[
    "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "usize", "isize", "f32", "f64", "bool",
    "char", "str",
];

const COMMON_BUILTIN_NAMES: &[&str] = &[
    "println_i64",
    "print_i64",
    "println_u64",
    "println_f64",
    "println_bool",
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
    Char,
    Str,
    Unit,
    Never,
    Struct(String),
    Enum(String),
    Generic { name: String, args: Vec<Type> },
    Tuple(Vec<Type>),
    Slice(Box<Type>),
    FnPtr {
        params: Vec<Type>,
        ret: Box<Type>,
        effects: Vec<String>,
        is_unsafe: bool,
        is_extern: bool,
    },
    Closure {
        params: Vec<Type>,
        ret: Box<Type>,
        effects: Vec<String>,
        captures: Box<Vec<(String, Type)>>,
    },
    TypeParam(String),
    Ref { mutable: bool, inner: Box<Type> },
    RawPtr { mutable: bool, inner: Box<Type> },
    Box(Box<Type>),
    Array { elem: Box<Type>, len: usize },
    Simd { elem: Box<Type>, lanes: usize },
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
            | Type::Char
            | Type::Str
            | Type::Unit
            | Type::Never
            | Type::FnPtr { .. }
            | Type::Simd { .. }
            | Type::RawPtr { .. }
            | Type::Error => true,
            Type::Ref { mutable: false, .. } => true,
            Type::Array { elem, .. } => elem.is_copy(),
            Type::Tuple(elems) => elems.iter().all(|e| e.is_copy()),
            Type::Closure { captures, .. } => captures.is_empty(),
            Type::Box(_)
            | Type::Struct(_)
            | Type::Enum(_)
            | Type::Generic { .. }
            | Type::Slice(_)
            | Type::TypeParam(_)
            | Type::Ref { mutable: true, .. } => false,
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
            Type::Char => write!(f, "char"),
            Type::Str => write!(f, "str"),
            Type::Unit => write!(f, "()"),
            Type::Never => write!(f, "!"),
            Type::Struct(s) | Type::Enum(s) | Type::TypeParam(s) => write!(f, "{}", s),
            Type::Generic { name, args } => {
                let s: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                write!(f, "{}<{}>", name, s.join(", "))
            }
            Type::Tuple(elems) => {
                let s: Vec<String> = elems.iter().map(|e| e.to_string()).collect();
                write!(f, "({})", s.join(", "))
            }
            Type::Slice(inner) => write!(f, "[{}]", inner),
            Type::FnPtr {
                params,
                ret,
                effects,
                is_unsafe,
                is_extern,
            } => {
                let s: Vec<String> = params.iter().map(|p| p.to_string()).collect();
                let prefix = match (*is_unsafe, *is_extern) {
                    // SAFETY-REVIEW: Display formatting for extern/unsafe function pointer types.
                    (_, true) => "extern \"C\" fn",
                    // SAFETY-REVIEW: Display formatting for unsafe function pointer types.
                    (true, false) => "unsafe fn",
                    (false, false) => "fn",
                };
                if effects.is_empty() {
                    write!(f, "{}({}) -> {}", prefix, s.join(", "), ret)
                } else {
                    write!(
                        f,
                        "{}({}) -> {} needs {}",
                        prefix,
                        s.join(", "),
                        ret,
                        effects.join(", ")
                    )
                }
            }
            Type::Closure {
                params,
                ret,
                effects,
                captures,
            } => {
                let s: Vec<String> = params.iter().map(|p| p.to_string()).collect();
                if captures.is_empty() {
                    if effects.is_empty() {
                        write!(f, "fn({}) -> {}", s.join(", "), ret)
                    } else {
                        write!(
                            f,
                            "fn({}) -> {} needs {}",
                            s.join(", "),
                            ret,
                            effects.join(", ")
                        )
                    }
                } else if effects.is_empty() {
                    write!(f, "closure({}) -> {}", s.join(", "), ret)
                } else {
                    write!(
                        f,
                        "closure({}) -> {} needs {}",
                        s.join(", "),
                        ret,
                        effects.join(", ")
                    )
                }
            }
            Type::Ref { mutable: false, inner } => write!(f, "&{}", inner),
            Type::Ref { mutable: true, inner } => write!(f, "&mut {}", inner),
            Type::RawPtr { mutable: false, inner } => write!(f, "*const {}", inner),
            Type::RawPtr { mutable: true, inner } => write!(f, "*mut {}", inner),
            Type::Box(inner) => write!(f, "Box<{}>", inner),
            Type::Array { elem, len } => write!(f, "[{}; {}]", elem, len),
            Type::Simd { elem, lanes } => write!(f, "Simd<{}, {}>", elem, lanes),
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
    pub is_const: bool,
    pub ty: Type,
    pub init_value: Option<ConstValue>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EnumVariantInfo {
    pub name: String,
    pub tag: i64,
    pub fields: Vec<(String, Type)>,
    pub tuple_fields: Vec<Type>,
    pub struct_fields: Vec<(String, Type)>,
    pub is_struct: bool,
    pub is_tuple: bool,
}

#[derive(Debug, Clone)]
pub struct EnumInfo {
    pub name: String,
    pub generics: Vec<String>,
    pub variants: Vec<EnumVariantInfo>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EffectInfo {
    pub name: String,
    pub generics: Vec<String>,
    pub operations: HashMap<String, FnSig>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct EffectImplMethod {
    pub mangled_name: String,
    pub sig: FnSig,
    pub has_self: bool,
    pub self_by_ref: bool,
    pub self_mutable: bool,
}

#[derive(Debug, Clone)]
pub struct EffectImplInfo {
    pub effect_type_args: HashMap<String, Type>,
    pub methods: HashMap<String, EffectImplMethod>,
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

/// Structured receiver access requirement for a resolved method call.
/// Shared between `ichor-typeck` and `ichor-borrowck` so user-defined methods
/// and built-in collection/iterator methods enforce one unified mutability contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverMode {
    /// Method borrows `self` immutably (`&self` / `view self`).
    SharedRef,
    /// Method requires exclusive mutable access to `self` (`&mut self` / `mut self`).
    MutRef,
    /// Method consumes `self` by value (`move self` / `into_iter`).
    Move,
}

/// Returns `true` if `ty` is an immutable reference `&T` or passes through an
/// immutable reference via nested references or `Box` wrappers (e.g. `&&T`,
/// `& &mut T`, `&mut &T`, `Box<&T>`, `&Box<T>`).
pub fn receiver_has_immutable_ref(ty: &Type) -> bool {
    match ty {
        Type::Ref { mutable: false, .. } => true,
        Type::Ref {
            mutable: true,
            inner,
        }
        | Type::Box(inner) => receiver_has_immutable_ref(inner),
        _ => false,
    }
}

fn receiver_mode_from_param(is_mut: bool, ty: &Type) -> ReceiverMode {
    match ty {
        Type::Ref { mutable: true, .. } => ReceiverMode::MutRef,
        Type::Ref { mutable: false, .. } => ReceiverMode::SharedRef,
        _ if is_mut => ReceiverMode::MutRef,
        _ => ReceiverMode::SharedRef,
    }
}

#[derive(Debug, Clone)]
pub struct TypedProgram {
    pub structs: HashMap<String, StructInfo>,
    pub enums: HashMap<String, EnumInfo>,
    pub functions: HashMap<String, FnSig>,
    pub statics: HashMap<String, StaticInfo>,
    pub trait_impls: HashMap<(String, MarkerTrait), TraitImplInfo>,
    pub expr_types: HashMap<(ModuleId, LocalExprId), Type>,
    pub pattern_binding_types: HashMap<(Span, String), Type>,
    pub method_resolutions: HashMap<(ModuleId, LocalExprId), (String, Option<bool>)>,
    pub method_receiver_modes: HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    pub warnings: Vec<Diagnostic>,
    pub lowered_program: Option<Program>,
    pub effects: HashMap<String, EffectInfo>,
    pub effect_impls: HashMap<(String, String), EffectImplInfo>,
    pub fn_needs: HashMap<String, Vec<String>>,
    pub fn_fails: HashMap<String, Vec<Type>>,
    pub fails_result_enums: HashMap<String, (Type, Vec<Type>)>,
    pub try_catch_err_types: HashMap<(ModuleId, LocalExprId), Type>,
}

/// Returns the diagnostic safety note if `name` is an unsafe built-in intrinsic
/// that requires an `unsafe` block or `unsafe fn` (`E0402`), or `None` if safe.
fn unsafe_builtin_note(name: &str) -> Option<&'static str> {
    match name {
        "str_from_raw" => Some(
            "constructing a `str` from a raw pointer and length requires valid UTF-8 memory for the slice lifetime",
        ),
        "mem_alloc"
        | "mem_realloc"
        | "mem_dealloc"
        | "mem_read_i64"
        | "mem_write_i64"
        | "mem_read_u64"
        | "mem_write_u64"
        | "mem_read_u8"
        | "mem_write_u8"
        | "mem_copy_bytes"
        | "mem_zero_bytes"
        | "mem_read"
        | "mem_write"
        | "mem_ref"
        | "mem_ref_mut"
        | "mem_slice"
        | "mem_slice_mut" => Some(
            "raw memory intrinsics bypass bounds, alignment, lifetime, and aliasing checks",
        ),
        "sync_mutex_get" | "sync_rwlock_get" => Some(
            "raw lockless mutex/rwlock accessors do not verify lock ownership; use `MutexGuard`, `RwLockReadGuard`, or `RwLockWriteGuard` in safe code",
        ),
        "sync_mutex_set" | "sync_rwlock_set" => Some(
            "raw lockless mutex/rwlock accessors do not verify lock ownership; use `MutexGuard` or `RwLockWriteGuard` in safe code",
        ),
        _ => None,
    }
}

/// Returns `true` if `name` is a built-in intrinsic that requires `unsafe`.
pub fn is_unsafe_builtin(name: &str) -> bool {
    unsafe_builtin_note(name).is_some()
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

/// Resolves a parsed `TypeExpr` against known structs, a normative `TypeEnv`,
/// in-scope generic type parameters, optional `Self` type, and associated types.
pub fn resolve_type_expr_in_ctx(
    ty: &TypeExpr,
    structs: &HashMap<String, StructInfo>,
    env: &TypeEnv,
    type_params: &[String],
    self_type: Option<&Type>,
    assoc_types: Option<&HashMap<String, Type>>,
) -> Result<Type, Diagnostic> {
    resolve_type_in_ctx(ty, structs, env, type_params, self_type, assoc_types)
}

/// Checks a single function body against a pre-resolved symbol table, returning
/// per-expression types and any diagnostics emitted for that function.
pub fn check_single_fn(
    fn_def: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
) -> (HashMap<(ModuleId, LocalExprId), Type>, Vec<Diagnostic>) {
    let mut checker = FnChecker::new(
        structs,
        functions,
        statics,
        trait_impls,
        &fn_def.name,
        fn_def.is_unsafe,
    );
    checker.check_fn(fn_def);
    (checker.expr_types, checker.errors)
}

/// Checks a single function body against a pre-resolved symbol table and normative `TypeEnv`,
/// returning per-expression types and any diagnostics emitted for that function.
pub fn check_single_fn_with_env(
    fn_def: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> (HashMap<(ModuleId, LocalExprId), Type>, Vec<Diagnostic>) {
    let (expr_types, _, errors) = check_single_fn_with_env_and_receivers(
        fn_def,
        structs,
        functions,
        statics,
        trait_impls,
        env,
    );
    (expr_types, errors)
}

/// Checks a single function body against a pre-resolved symbol table and normative `TypeEnv`,
/// Full per-function checking result including `method_resolutions` and `pattern_binding_types`
/// needed by per-module MIR lowering.
#[derive(Debug, Clone, Default)]
pub struct SingleFnCheckResult {
    pub expr_types: HashMap<(ModuleId, LocalExprId), Type>,
    pub pattern_binding_types: HashMap<(Span, String), Type>,
    pub method_resolutions: HashMap<(ModuleId, LocalExprId), (String, Option<bool>)>,
    pub method_receiver_modes: HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    pub errors: Vec<Diagnostic>,
}

/// Checks a single function against a pre-resolved symbol table and `TypeEnv`,
/// returning all per-expression type, pattern binding, method resolution, and receiver maps.
pub fn check_single_fn_full(
    fn_def: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> SingleFnCheckResult {
    let mut checker = FnChecker::new_with_env(
        structs,
        functions,
        statics,
        trait_impls,
        Some(env),
        &fn_def.name,
        fn_def.is_unsafe,
    );
    checker.check_fn(fn_def);
    SingleFnCheckResult {
        expr_types: checker.expr_types,
        pattern_binding_types: checker.pattern_binding_types,
        method_resolutions: checker.method_resolutions,
        method_receiver_modes: checker.method_receiver_modes,
        errors: checker.errors,
    }
}

/// Checks a single function against a pre-resolved symbol table and `TypeEnv`,
/// returning per-expression types, recorded method receiver modes, and any diagnostics.
#[allow(clippy::type_complexity)]
pub fn check_single_fn_with_env_and_receivers(
    fn_def: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> (
    HashMap<(ModuleId, LocalExprId), Type>,
    HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    Vec<Diagnostic>,
) {
    let mut checker = FnChecker::new_with_env(
        structs,
        functions,
        statics,
        trait_impls,
        Some(env),
        &fn_def.name,
        fn_def.is_unsafe,
    );
    checker.check_fn(fn_def);
    (
        checker.expr_types,
        checker.method_receiver_modes,
        checker.errors,
    )
}

/// Checks a single method inside an `impl` block against a pre-resolved symbol table and `TypeEnv`,
/// returning per-expression types and any diagnostics emitted for that method.
#[allow(clippy::too_many_arguments)]
pub fn check_single_impl_method_with_env(
    imp: &ImplDef,
    method: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> (HashMap<(ModuleId, LocalExprId), Type>, Vec<Diagnostic>) {
    let (expr_types, _, errors) = check_single_impl_method_with_env_and_receivers(
        imp,
        method,
        structs,
        functions,
        statics,
        trait_impls,
        env,
    );
    (expr_types, errors)
}

/// Checks a single method inside an `impl` block against a pre-resolved symbol table and `TypeEnv`,
/// returning per-expression types, recorded method receiver modes, and any diagnostics.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn check_single_impl_method_with_env_and_receivers(
    imp: &ImplDef,
    method: &FnDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> (
    HashMap<(ModuleId, LocalExprId), Type>,
    HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    Vec<Diagnostic>,
) {
    let impl_tparams: Vec<String> = imp.generics.iter().map(generic_param_name).collect();
    let self_ty = resolve_type_in_ctx(&imp.target_type, structs, env, &impl_tparams, None, None)
        .unwrap_or(Type::Error);
    let target_name =
        extract_type_name(&imp.target_type).unwrap_or_else(|| self_ty.to_string());
    let mut assoc_map: HashMap<String, Type> = HashMap::new();
    for ta in &imp.assoc_types {
        if let Ok(resolved) =
            resolve_type_in_ctx(&ta.ty, structs, env, &impl_tparams, Some(&self_ty), None)
        {
            assoc_map.insert(ta.name.clone(), resolved);
        }
    }
    let mut checker = FnChecker::new_with_env(
        structs,
        functions,
        statics,
        trait_impls,
        Some(env),
        &method.name,
        method.is_unsafe,
    );
    checker.active_effects = method
        .needs
        .iter()
        .filter_map(|p| p.last().cloned())
        .map(|eff_name| (eff_name, ActiveEffectBinding::from_needs()))
        .collect();
    checker.current_fails = env
        .impl_method_fails
        .get(&(target_name.clone(), method.name.clone()))
        .cloned()
        .unwrap_or_default();
    checker.self_type = Some(self_ty);
    checker.assoc_types = assoc_map;
    for g in &impl_tparams {
        checker.type_params.push(g.clone());
    }
    for g in &method.generics {
        let gname = generic_param_name(g);
        if !checker.type_params.contains(&gname) {
            checker.type_params.push(gname);
        }
    }
    if let Some(sig) = env.impl_methods.get(&(target_name, method.name.clone())) {
        checker.expected_return = match &sig.return_type {
            Type::Enum(en) => env
                .fails_result_enums
                .get(en)
                .map(|(ok_ty, _)| ok_ty.clone())
                .unwrap_or_else(|| sig.return_type.clone()),
            other => other.clone(),
        };
        checker.in_async_fn = sig.is_async;
        checker.check_method(method, sig);
    }
    (
        checker.expr_types,
        checker.method_receiver_modes,
        checker.errors,
    )
}

/// Checks a single `static` initializer expression against a pre-resolved symbol table.
pub fn check_single_static(
    st: &StaticDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
) -> (HashMap<(ModuleId, LocalExprId), Type>, Vec<Diagnostic>) {
    let empty_consts = HashMap::new();
    let (et, _val, errs) = check_single_static_inner(
        st,
        structs,
        functions,
        statics,
        trait_impls,
        None,
        &empty_consts,
    );
    (et, errs)
}

/// Checks a single `static` initializer expression against a pre-resolved symbol table and `TypeEnv`.
pub fn check_single_static_with_env(
    st: &StaticDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> (HashMap<(ModuleId, LocalExprId), Type>, Vec<Diagnostic>) {
    let empty_consts = HashMap::new();
    let (et, _val, errs) = check_single_static_inner(
        st,
        structs,
        functions,
        statics,
        trait_impls,
        Some(env),
        &empty_consts,
    );
    (et, errs)
}

/// Return value of single-item `static`/`const` checking with constant evaluation.
pub type SingleStaticCheckResult = (
    HashMap<(ModuleId, LocalExprId), Type>,
    Option<ConstValue>,
    Vec<Diagnostic>,
);

/// Checks a single `static` initializer expression against a pre-resolved symbol table, `TypeEnv`,
/// and `const` initializer map, returning the evaluated constant value on success.
pub fn check_single_static_with_env_and_consts(
    st: &StaticDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
    const_inits: &HashMap<String, &Expr>,
) -> SingleStaticCheckResult {
    check_single_static_inner(
        st,
        structs,
        functions,
        statics,
        trait_impls,
        Some(env),
        const_inits,
    )
}

fn check_single_static_inner(
    st: &StaticDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: Option<&TypeEnv>,
    const_inits: &HashMap<String, &Expr>,
) -> SingleStaticCheckResult {
    let Some(info) = statics.get(&st.name) else {
        return (HashMap::new(), None, Vec::new());
    };
    let mut checker =
        FnChecker::new_with_env(structs, functions, statics, trait_impls, env, "", false);
    if !info.ty.is_error() {
        let empty_enums = HashMap::new();
        let empty_sg = HashMap::new();
        let empty_tpb = HashMap::new();
        let cctx = ConcurrencyCtx {
            structs,
            enums: env.map(|e| &e.enums).unwrap_or(&empty_enums),
            trait_impls,
            struct_generics: env.map(|e| &e.struct_generics).unwrap_or(&empty_sg),
            type_param_bounds: &empty_tpb,
        };
        if let Err(violation) = check_type_sync(&info.ty, &cctx) {
            checker.errors.push(build_trait_violation_diagnostic(
                &format!("static {}", st.name),
                &info.ty,
                &violation,
                st.span,
            ));
        }
    }
    let init_ty = checker.check_expr(&st.init, Some(&info.ty));
    let mut init_val = None;
    if !types_compatible(&init_ty, &info.ty) {
        checker.errors.push(Diagnostic::error(
            "E0205",
            format!(
                "type mismatch in `static {}`: expected `{}`, found `{}`",
                st.name, info.ty, init_ty
            ),
            st.init.span,
        ));
    } else if !info.ty.is_error() && !init_ty.is_error() {
        let mut visiting = HashSet::new();
        match eval_const_expr(&st.init, &info.ty, statics, const_inits, &mut visiting) {
            Ok(v) => init_val = Some(v),
            Err(e) => {
                checker.errors.push(Diagnostic::error(
                    "E0266",
                    format!("invalid initializer for `static {}`: {}", st.name, e),
                    st.init.span,
                ));
            }
        }
    }
    (checker.expr_types, init_val, checker.errors)
}

/// Checks a single `const` initializer expression against a pre-resolved symbol table and `TypeEnv`.
pub fn check_single_const_with_env(
    c: &ConstDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
) -> (HashMap<(ModuleId, LocalExprId), Type>, Vec<Diagnostic>) {
    let empty_consts = HashMap::new();
    let (et, _val, errs) = check_single_const_with_env_and_consts(
        c,
        structs,
        functions,
        statics,
        trait_impls,
        env,
        &empty_consts,
    );
    (et, errs)
}

/// Checks a single `const` initializer expression against a pre-resolved symbol table, `TypeEnv`,
/// and `const` initializer map, returning the evaluated constant value on success.
pub fn check_single_const_with_env_and_consts(
    c: &ConstDef,
    structs: &HashMap<String, StructInfo>,
    functions: &HashMap<String, FnSig>,
    statics: &HashMap<String, StaticInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: &TypeEnv,
    const_inits: &HashMap<String, &Expr>,
) -> SingleStaticCheckResult {
    let Some(info) = statics.get(&c.name) else {
        return (HashMap::new(), None, Vec::new());
    };
    let mut checker =
        FnChecker::new_with_env(structs, functions, statics, trait_impls, Some(env), "", false);
    let init_ty = checker.check_expr(&c.init, Some(&info.ty));
    let mut init_val = None;
    if !types_compatible(&init_ty, &info.ty) {
        checker.errors.push(Diagnostic::error(
            "E0205",
            format!(
                "type mismatch in `const {}`: expected `{}`, found `{}`",
                c.name, info.ty, init_ty
            ),
            c.init.span,
        ));
    } else if !info.ty.is_error() && !init_ty.is_error() {
        let mut visiting = HashSet::new();
        visiting.insert(c.name.clone());
        match eval_const_expr(&c.init, &info.ty, statics, const_inits, &mut visiting) {
            Ok(v) => init_val = Some(v),
            Err(e) => {
                checker.errors.push(Diagnostic::error(
                    "E0266",
                    format!("invalid initializer for `const {}`: {}", c.name, e),
                    c.init.span,
                ));
            }
        }
    }
    (checker.expr_types, init_val, checker.errors)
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

#[derive(Debug, Clone, Default)]
pub struct TypeEnv {
    pub enums: HashMap<String, EnumInfo>,
    pub type_aliases: HashMap<String, Type>,
    pub traits: HashMap<String, TraitDef>,
    pub impl_methods: HashMap<(String, String), FnSig>,
    pub impl_method_needs: HashMap<(String, String), Vec<String>>,
    pub impl_method_fails: HashMap<(String, String), Vec<Type>>,
    pub effects: HashMap<String, EffectInfo>,
    pub effect_impls: HashMap<(String, String), EffectImplInfo>,
    pub struct_generics: HashMap<String, Vec<String>>,
    pub struct_is_tuple: HashMap<String, bool>,
    pub fn_generics: HashMap<String, Vec<String>>,
    pub fn_marker_bounds: HashMap<String, HashMap<String, std::collections::HashSet<MarkerTrait>>>,
    pub fn_fails: HashMap<String, Vec<Type>>,
    pub fails_result_enums: HashMap<String, (Type, Vec<Type>)>,
    pub fn_needs: HashMap<String, Vec<String>>,
}

pub fn canonicalize_fail_types(tys: &[Type]) -> Vec<Type> {
    let mut keyed: Vec<(String, Type)> = Vec::new();
    for ty in tys {
        if ty.is_error() {
            continue;
        }
        let key = mangle_resolved_type(ty);
        if !keyed.iter().any(|(k, _)| k == &key) {
            keyed.push((key, ty.clone()));
        }
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.into_iter().map(|(_, t)| t).collect()
}

fn synthesize_fails_union_enum(
    fail_tys: &[Type],
    enums: &mut HashMap<String, EnumInfo>,
    span: Span,
) -> Type {
    let canonical = canonicalize_fail_types(fail_tys);
    match canonical.len() {
        0 => Type::Unit,
        1 => canonical.into_iter().next().unwrap(),
        _ => {
            let suffix = canonical
                .iter()
                .map(mangle_resolved_type)
                .collect::<Vec<_>>()
                .join("__");
            let union_name = format!("__FailsUnion_{}", suffix);
            enums.entry(union_name.clone()).or_insert_with(|| {
                let variants = canonical
                    .iter()
                    .enumerate()
                    .map(|(i, ety)| {
                        let fields = if *ety == Type::Unit {
                            Vec::new()
                        } else {
                            vec![("_0".to_string(), ety.clone())]
                        };
                        let tuple_fields = if *ety == Type::Unit {
                            Vec::new()
                        } else {
                            vec![ety.clone()]
                        };
                        EnumVariantInfo {
                            name: mangle_resolved_type(ety),
                            tag: i as i64,
                            is_tuple: !tuple_fields.is_empty(),
                            is_struct: false,
                            fields,
                            tuple_fields,
                            struct_fields: Vec::new(),
                        }
                    })
                    .collect();
                EnumInfo {
                    name: union_name.clone(),
                    generics: Vec::new(),
                    variants,
                    span,
                }
            });
            Type::Enum(union_name)
        }
    }
}

pub fn synthesize_fails_result_enum(
    ok_ty: &Type,
    fail_tys: &[Type],
    enums: &mut HashMap<String, EnumInfo>,
    fails_result_enums: &mut HashMap<String, (Type, Vec<Type>)>,
    span: Span,
) -> Type {
    let canonical = canonicalize_fail_types(fail_tys);
    let err_ty = synthesize_fails_union_enum(&canonical, enums, span);
    let err_suffix = canonical
        .iter()
        .map(mangle_resolved_type)
        .collect::<Vec<_>>()
        .join("_");
    let res_name = format!("__FailsResult_{}__{}", mangle_resolved_type(ok_ty), err_suffix);
    enums.entry(res_name.clone()).or_insert_with(|| {
        let ok_fields = if *ok_ty == Type::Unit {
            Vec::new()
        } else {
            vec![("_0".to_string(), ok_ty.clone())]
        };
        let ok_tuple = if *ok_ty == Type::Unit {
            Vec::new()
        } else {
            vec![ok_ty.clone()]
        };
        let err_fields = if err_ty == Type::Unit {
            Vec::new()
        } else {
            vec![("_0".to_string(), err_ty.clone())]
        };
        let err_tuple = if err_ty == Type::Unit {
            Vec::new()
        } else {
            vec![err_ty.clone()]
        };
        EnumInfo {
            name: res_name.clone(),
            generics: Vec::new(),
            variants: vec![
                EnumVariantInfo {
                    name: "Ok".to_string(),
                    tag: 0,
                    is_tuple: !ok_tuple.is_empty(),
                    is_struct: false,
                    fields: ok_fields,
                    tuple_fields: ok_tuple,
                    struct_fields: Vec::new(),
                },
                EnumVariantInfo {
                    name: "Err".to_string(),
                    tag: 1,
                    is_tuple: !err_tuple.is_empty(),
                    is_struct: false,
                    fields: err_fields,
                    tuple_fields: err_tuple,
                    struct_fields: Vec::new(),
                },
            ],
            span,
        }
    });
    fails_result_enums
        .entry(res_name.clone())
        .or_insert_with(|| (ok_ty.clone(), canonical));
    Type::Enum(res_name)
}

fn flatten_program_items<'a>(items: &'a [Item], out: &mut Vec<(usize, &'a Item)>, root_idx: Option<usize>) {
    for (idx, item) in items.iter().enumerate() {
        let report_idx = root_idx.unwrap_or(idx);
        match item {
            Item::Mod(m) => {
                if let Some(sub_items) = &m.items {
                    flatten_program_items(sub_items, out, Some(report_idx));
                }
            }
            _ => out.push((report_idx, item)),
        }
    }
}

fn generic_param_name(g: &GenericParam) -> String {
    match g {
        GenericParam::Type { name, .. } | GenericParam::Const { name, .. } => name.clone(),
    }
}

fn extract_type_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Named(n) => Some(n.clone()),
        TypeExprKind::Generic { name, .. } => Some(name.clone()),
        TypeExprKind::Path(segs) => segs.last().cloned(),
        _ => None,
    }
}

fn mangle_resolved_type(ty: &Type) -> String {
    match ty {
        Type::I8 => "i8".to_string(),
        Type::U8 => "u8".to_string(),
        Type::I16 => "i16".to_string(),
        Type::U16 => "u16".to_string(),
        Type::I32 => "i32".to_string(),
        Type::U32 => "u32".to_string(),
        Type::I64 => "i64".to_string(),
        Type::U64 => "u64".to_string(),
        Type::F32 => "f32".to_string(),
        Type::F64 => "f64".to_string(),
        Type::Bool => "bool".to_string(),
        Type::Char => "char".to_string(),
        Type::Str => "str".to_string(),
        Type::Unit => "unit".to_string(),
        Type::Never => "never".to_string(),
        Type::Struct(n) | Type::Enum(n) | Type::TypeParam(n) => n.clone(),
        Type::Generic { name, args } => mangle_generic_type(name, args),
        Type::Tuple(elems) => {
            let mut s = "tup".to_string();
            for e in elems {
                s.push('_');
                s.push_str(&mangle_resolved_type(e));
            }
            s
        }
        Type::Slice(inner) => format!("slice_{}", mangle_resolved_type(inner)),
        Type::Ref {
            mutable: false,
            inner,
        } => format!("ref_{}", mangle_resolved_type(inner)),
        Type::Ref {
            mutable: true,
            inner,
        } => format!("mutref_{}", mangle_resolved_type(inner)),
        Type::RawPtr {
            mutable: false,
            inner,
        } => format!("ptr_{}", mangle_resolved_type(inner)),
        Type::RawPtr {
            mutable: true,
            inner,
        } => format!("mutptr_{}", mangle_resolved_type(inner)),
        Type::Box(inner) => format!("Box_{}", mangle_resolved_type(inner)),
        Type::Array { elem, len } => format!("arr_{}_{}", mangle_resolved_type(elem), len),
        Type::Simd { elem, lanes } => format!("simd_{}_{}", mangle_resolved_type(elem), lanes),
        Type::FnPtr {
            params,
            ret,
            effects,
            is_unsafe,
            is_extern,
        } => {
            let mut s = if *is_extern {
                "extern_fn".to_string()
            } else if *is_unsafe {
                "unsafe_fn".to_string()
            } else {
                "fn".to_string()
            };
            for p in params {
                s.push('_');
                s.push_str(&mangle_resolved_type(p));
            }
            s.push_str("_to_");
            s.push_str(&mangle_resolved_type(ret));
            if !effects.is_empty() {
                s.push_str("_needs");
                for ef in effects {
                    s.push('_');
                    s.push_str(ef);
                }
            }
            s
        }
        Type::Closure {
            params,
            ret,
            effects,
            captures,
        } => {
            let mut s = "closure".to_string();
            for p in params {
                s.push('_');
                s.push_str(&mangle_resolved_type(p));
            }
            s.push_str("_to_");
            s.push_str(&mangle_resolved_type(ret));
            if !effects.is_empty() {
                s.push_str("_needs");
                for ef in effects {
                    s.push('_');
                    s.push_str(ef);
                }
            }
            if !captures.is_empty() {
                s.push_str("_cap");
                for (cname, cty) in captures.iter() {
                    s.push('_');
                    s.push_str(cname);
                    s.push('_');
                    s.push_str(&mangle_resolved_type(cty));
                }
            }
            s
        }
        Type::Error => "err".to_string(),
    }
}

fn mangle_generic_type(name: &str, args: &[Type]) -> String {
    let mut s = name.to_string();
    for a in args {
        s.push_str("__");
        s.push_str(&mangle_resolved_type(a));
    }
    s
}

fn types_compatible(actual: &Type, expected: &Type) -> bool {
    if actual == expected || actual.is_error() || expected.is_error() {
        return true;
    }
    if matches!(actual, Type::Never | Type::TypeParam(_))
        || matches!(expected, Type::Never | Type::TypeParam(_))
    {
        return true;
    }
    match (actual, expected) {
        (
            Type::Str,
            Type::RawPtr {
                mutable: false,
                inner,
            },
        )
        | (
            Type::RawPtr {
                mutable: false,
                inner,
            },
            Type::Str,
        ) if matches!(inner.as_ref(), Type::U8) => true,
        (
            Type::Ref {
                mutable: m1,
                inner: i1,
            },
            Type::Ref {
                mutable: m2,
                inner: i2,
            },
        ) => (*m1 == *m2 || (*m1 && !*m2)) && types_compatible(i1, i2),
        (Type::Box(a), Type::Box(b)) => types_compatible(a, b),
        (Type::Slice(a), Type::Slice(b)) => types_compatible(a, b),
        (Type::Array { elem: a, len: l1 }, Type::Array { elem: b, len: l2 }) => {
            l1 == l2 && types_compatible(a, b)
        }
        (Type::Tuple(a), Type::Tuple(b)) => {
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| types_compatible(x, y))
        }
        (
            Type::Generic {
                name: n1,
                args: a1,
            },
            Type::Generic {
                name: n2,
                args: a2,
            },
        ) => {
            n1 == n2
                && (a1.is_empty()
                    || a2.is_empty()
                    || (a1.len() == a2.len()
                        && a1.iter().zip(a2.iter()).all(|(x, y)| types_compatible(x, y))))
        }
        (Type::Struct(n1), Type::Generic { name: n2, args })
        | (Type::Generic { name: n2, args }, Type::Struct(n1))
        | (Type::Enum(n1), Type::Generic { name: n2, args })
        | (Type::Generic { name: n2, args }, Type::Enum(n1)) => {
            n1 == n2 || (!args.is_empty() && n1 == &mangle_generic_type(n2, args))
        }
        (
            Type::FnPtr {
                params: p1,
                ret: r1,
                effects: e1,
                is_unsafe: u1,
                is_extern: ext1,
            },
            Type::FnPtr {
                params: p2,
                ret: r2,
                effects: e2,
                is_unsafe: u2,
                is_extern: ext2,
            },
        ) => {
            let actual_requires_unsafe = *u1 || *ext1;
            let expected_allows_unsafe = *u2 || *ext2;
            (!actual_requires_unsafe || expected_allows_unsafe)
                && p1.len() == p2.len()
                && p1.iter().zip(p2.iter()).all(|(x, y)| types_compatible(y, x))
                && types_compatible(r1, r2)
                && e1.iter().all(|eff| e2.contains(eff))
        }
        (
            Type::Closure {
                params: p1,
                ret: r1,
                effects: e1,
                captures,
            },
            Type::FnPtr {
                params: p2,
                ret: r2,
                effects: e2,
                ..
            },
        ) => {
            captures.is_empty()
                && p1.len() == p2.len()
                && p1.iter().zip(p2.iter()).all(|(x, y)| types_compatible(y, x))
                && types_compatible(r1, r2)
                && e1.iter().all(|eff| e2.contains(eff))
        }
        (
            Type::Closure {
                params: p1,
                ret: r1,
                effects: e1,
                captures: c1,
            },
            Type::Closure {
                params: p2,
                ret: r2,
                effects: e2,
                captures: c2,
            },
        ) => {
            c1.len() == c2.len()
                && c1
                    .iter()
                    .zip(c2.iter())
                    .all(|((n1, t1), (n2, t2))| n1 == n2 && types_compatible(t1, t2))
                && p1.len() == p2.len()
                && p1.iter().zip(p2.iter()).all(|(x, y)| types_compatible(y, x))
                && types_compatible(r1, r2)
                && e1.iter().all(|eff| e2.contains(eff))
        }
        _ => false,
    }
}

fn canonicalize_effects(mut effects: Vec<String>) -> Vec<String> {
    effects.sort();
    effects.dedup();
    effects
}

fn subst_type_params(ty: &Type, subst: &HashMap<String, Type>) -> Type {
    if subst.is_empty() {
        return ty.clone();
    }
    match ty {
        Type::TypeParam(name) => subst.get(name).cloned().unwrap_or_else(|| ty.clone()),
        Type::Generic { name, args } => Type::Generic {
            name: name.clone(),
            args: args.iter().map(|a| subst_type_params(a, subst)).collect(),
        },
        Type::Tuple(elems) => Type::Tuple(elems.iter().map(|e| subst_type_params(e, subst)).collect()),
        Type::Slice(inner) => Type::Slice(Box::new(subst_type_params(inner, subst))),
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(subst_type_params(inner, subst)),
        },
        Type::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(subst_type_params(inner, subst)),
        },
        Type::Box(inner) => Type::Box(Box::new(subst_type_params(inner, subst))),
        Type::Array { elem, len } => Type::Array {
            elem: Box::new(subst_type_params(elem, subst)),
            len: *len,
        },
        Type::Simd { elem, lanes } => Type::Simd {
            elem: Box::new(subst_type_params(elem, subst)),
            lanes: *lanes,
        },
        Type::FnPtr {
            params,
            ret,
            effects,
            is_unsafe,
            is_extern,
        } => Type::FnPtr {
            params: params.iter().map(|p| subst_type_params(p, subst)).collect(),
            ret: Box::new(subst_type_params(ret, subst)),
            effects: effects.clone(),
            is_unsafe: *is_unsafe,
            is_extern: *is_extern,
        },
        Type::Closure {
            params,
            ret,
            effects,
            captures,
        } => Type::Closure {
            params: params.iter().map(|p| subst_type_params(p, subst)).collect(),
            ret: Box::new(subst_type_params(ret, subst)),
            effects: effects.clone(),
            captures: Box::new(
                captures
                    .iter()
                    .map(|(n, t)| (n.clone(), subst_type_params(t, subst)))
                    .collect(),
            ),
        },
        other => other.clone(),
    }
}

fn infer_type_params(pattern: &Type, concrete: &Type, out: &mut HashMap<String, Type>) {
    if concrete.is_error() || matches!(concrete, Type::TypeParam(_)) {
        return;
    }
    match (pattern, concrete) {
        (Type::TypeParam(tp), _) => {
            out.entry(tp.clone()).or_insert_with(|| concrete.clone());
        }
        (Type::Ref { inner: a, .. }, Type::Ref { inner: b, .. })
        | (Type::RawPtr { inner: a, .. }, Type::RawPtr { inner: b, .. })
        | (Type::Box(a), Type::Box(b))
        | (Type::Slice(a), Type::Slice(b))
        | (Type::Array { elem: a, .. }, Type::Array { elem: b, .. }) => {
            infer_type_params(a, b, out);
        }
        (Type::Tuple(a), Type::Tuple(b)) => {
            for (x, y) in a.iter().zip(b.iter()) {
                infer_type_params(x, y, out);
            }
        }
        (Type::Generic { name: n1, args: a1 }, Type::Generic { name: n2, args: a2 }) if n1 == n2 => {
            for (x, y) in a1.iter().zip(a2.iter()) {
                infer_type_params(x, y, out);
            }
        }
        (
            Type::FnPtr {
                params: p1,
                ret: r1,
                ..
            },
            Type::FnPtr {
                params: p2,
                ret: r2,
                ..
            }
            | Type::Closure {
                params: p2,
                ret: r2,
                ..
            },
        )
        | (
            Type::Closure {
                params: p1,
                ret: r1,
                ..
            },
            Type::Closure {
                params: p2,
                ret: r2,
                ..
            }
            | Type::FnPtr {
                params: p2,
                ret: r2,
                ..
            },
        ) => {
            for (x, y) in p1.iter().zip(p2.iter()) {
                infer_type_params(x, y, out);
            }
            infer_type_params(r1, r2, out);
        }
        _ => {}
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HandlerMutability {
    Owned,
    MutRef,
    SharedRef,
}

fn extract_handler_type_info(ty: &Type) -> Option<(String, HandlerMutability)> {
    match ty {
        Type::Struct(n) | Type::Enum(n) | Type::Generic { name: n, .. } => {
            Some((n.clone(), HandlerMutability::Owned))
        }
        Type::Box(inner) => {
            let (name, _) = extract_handler_type_info(inner)?;
            Some((name, HandlerMutability::Owned))
        }
        Type::Ref { mutable, inner } => {
            let (name, inner_mut) = extract_handler_type_info(inner)?;
            let cap = if *mutable {
                match inner_mut {
                    HandlerMutability::SharedRef => HandlerMutability::SharedRef,
                    HandlerMutability::Owned | HandlerMutability::MutRef => {
                        HandlerMutability::MutRef
                    }
                }
            } else {
                HandlerMutability::SharedRef
            };
            Some((name, cap))
        }
        _ => None,
    }
}

fn collect_async_frame_targets(ty: &Type, out: &mut Vec<String>) {
    match ty {
        Type::Struct(s) if s.starts_with("__AsyncFrame_") => {
            out.push(s["__AsyncFrame_".len()..].to_string());
        }
        Type::Tuple(elems) => {
            for e in elems {
                collect_async_frame_targets(e, out);
            }
        }
        Type::Generic { args, .. } => {
            for a in args {
                collect_async_frame_targets(a, out);
            }
        }
        Type::Ref { inner, .. }
        | Type::RawPtr { inner, .. }
        | Type::Box(inner)
        | Type::Slice(inner)
        | Type::Array { elem: inner, .. } => {
            collect_async_frame_targets(inner, out);
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub fn validate_and_record_effect_impl(
    handler_type: &str,
    effect_name: &str,
    effect_subst: &HashMap<String, Type>,
    impl_methods: &[(String, String, FnSig, Span)],
    impl_span: Span,
    env: &mut TypeEnv,
    errors: &mut Vec<Diagnostic>,
    report: bool,
) {
    let Some(eff_info) = env.effects.get(effect_name).cloned() else {
        return;
    };
    let mut method_map: HashMap<String, (String, FnSig, Span)> = HashMap::new();
    for (op_name, mangled, sig, span) in impl_methods {
        method_map.insert(op_name.clone(), (mangled.clone(), sig.clone(), *span));
    }
    let mut recorded: HashMap<String, EffectImplMethod> = HashMap::new();
    let mut op_names: Vec<&String> = eff_info.operations.keys().collect();
    op_names.sort();
    for op_name in op_names {
        let op_sig = &eff_info.operations[op_name];
        let Some((mangled, impl_sig, mspan)) = method_map.get(op_name) else {
            if report {
                errors.push(Diagnostic::error(
                    "E0501",
                    format!(
                        "missing operation `{}` in `impl {} for {}`",
                        op_name, effect_name, handler_type
                    ),
                    impl_span,
                ));
            }
            continue;
        };
        if impl_sig.is_unsafe && !op_sig.is_unsafe && report {
            errors.push(
                Diagnostic::error(
                    "E0501",
                    format!(
                        // SAFETY-REVIEW: diagnostic string enforcing E0501 effect handler safety contract.
                        "effect operation `{}` in `impl {} for {}` is declared safe, so it cannot be implemented as an `unsafe fn`",
                        op_name, effect_name, handler_type
                    ),
                    *mspan,
                )
                .with_secondary_span(
                    op_sig.span,
                    format!("effect operation `{}` is declared safe here", op_name),
                )
                .with_note(
                    // SAFETY-REVIEW: diagnostic note explaining E0501 safe effect handler requirement.
                    "remove `unsafe` from the handler method or declare the effect operation as `unsafe fn`",
                    None,
                ),
            );
        }
        if impl_sig.is_async != op_sig.is_async && report {
            let (msg, secondary_msg, note_msg) = if impl_sig.is_async {
                (
                    format!(
                        "effect operation `{}` in `impl {} for {}` is declared synchronous, so it cannot be implemented as an `async fn`",
                        op_name, effect_name, handler_type
                    ),
                    format!("effect operation `{}` is declared synchronous here", op_name),
                    "remove `async` from the handler method or declare the effect operation as `async fn`",
                )
            } else {
                (
                    format!(
                        "effect operation `{}` in `impl {} for {}` is declared `async fn`, so it must be implemented as an `async fn`",
                        op_name, effect_name, handler_type
                    ),
                    format!("effect operation `{}` is declared `async fn` here", op_name),
                    "add `async` to the handler method or remove `async` from the effect operation declaration",
                )
            };
            errors.push(
                Diagnostic::error("E0501", msg, *mspan)
                    .with_secondary_span(op_sig.span, secondary_msg)
                    .with_note(note_msg, None),
            );
        }
        let (has_self, self_by_ref, self_mutable, non_self_params) =
            if let Some((pname, _, pty)) = impl_sig.params.first() {
                if pname == "self" {
                    let (by_ref, is_mut) = match pty {
                        Type::Ref { mutable, .. } => (true, *mutable),
                        _ => {
                            if report {
                                errors.push(
                                    Diagnostic::error(
                                        "E0501",
                                        format!(
                                            "effect operation `{}` in `impl {} for {}` cannot take `self` by value",
                                            op_name, effect_name, handler_type
                                        ),
                                        *mspan,
                                    )
                                    .with_secondary_span(
                                        op_sig.span,
                                        format!("effect operation `{}` is declared here", op_name),
                                    )
                                    .with_note(
                                        "effect handlers may be invoked multiple times inside a `provide` block; use `&self` or `&mut self` instead",
                                        None,
                                    ),
                                );
                            }
                            (false, false)
                        }
                    };
                    (true, by_ref, is_mut, &impl_sig.params[1..])
                } else {
                    (false, false, false, impl_sig.params.as_slice())
                }
            } else {
                (false, false, false, impl_sig.params.as_slice())
            };
        if non_self_params.len() != op_sig.params.len() {
            if report {
                errors.push(Diagnostic::error(
                    "E0501",
                    format!(
                        "effect operation `{}` in `impl {} for {}` expects {} parameter(s), found {}",
                        op_name,
                        effect_name,
                        handler_type,
                        op_sig.params.len(),
                        non_self_params.len()
                    ),
                    *mspan,
                ));
            }
        } else {
            for ((_, _, impl_pty), (_, _, op_pty)) in
                non_self_params.iter().zip(op_sig.params.iter())
            {
                let expected_pty = subst_type_params(op_pty, effect_subst);
                if !types_compatible(&expected_pty, impl_pty) && report {
                    errors.push(
                        Diagnostic::error(
                            "E0501",
                            format!(
                                "parameter type mismatch for operation `{}` in `impl {} for {}`: expected `{}`, found `{}`",
                                op_name, effect_name, handler_type, expected_pty, impl_pty
                            ),
                            *mspan,
                        )
                        .with_secondary_span(
                            op_sig.span,
                            format!("effect operation `{}` is declared here", op_name),
                        ),
                    );
                }
            }
        }
        let expected_ret = subst_type_params(&op_sig.return_type, effect_subst);
        if !types_compatible(&impl_sig.return_type, &expected_ret)
            && report {
                errors.push(Diagnostic::error(
                    "E0501",
                    format!(
                        "return type mismatch for operation `{}` in `impl {} for {}`: expected `{}`, found `{}`",
                        op_name, effect_name, handler_type, expected_ret, impl_sig.return_type
                    ),
                    *mspan,
                ));
            }
        recorded.insert(
            op_name.clone(),
            EffectImplMethod {
                mangled_name: mangled.clone(),
                sig: impl_sig.clone(),
                has_self,
                self_by_ref,
                self_mutable,
            },
        );
    }
    env.effect_impls.insert(
        (handler_type.to_string(), effect_name.to_string()),
        EffectImplInfo {
            effect_type_args: effect_subst.clone(),
            methods: recorded,
        },
    );
}

fn check_program_impl(
    program: &Program,
    item_mask: Option<&[bool]>,
    stop_after_pass1_errors: bool,
) -> (TypedProgram, Vec<Diagnostic>) {
    let mut structs = HashMap::new();
    let mut functions = HashMap::new();
    let mut errors = Vec::new();
    let orig_program = program;
    let (lowered_program, lowered_effect_impls) =
        if item_mask.is_none() && lower::program_needs_lowering(program) {
            let (lowered, eff_impls, lower_errs) =
                lower::lower_high_level_program_with_meta(program);
            errors.extend(lower_errs);
            (Some(lowered), eff_impls)
        } else {
            (None, Vec::new())
        };
    let program = lowered_program.as_ref().unwrap_or(program);

    let mut statics = HashMap::new();
    let mut trait_impls: HashMap<(String, MarkerTrait), TraitImplInfo> = HashMap::new();
    let mut env = TypeEnv::default();

    let mut flat_items: Vec<(usize, &Item)> = Vec::new();
    flatten_program_items(&program.items, &mut flat_items, None);

    let should_report = |idx: usize| -> bool {
        item_mask
            .and_then(|m| m.get(idx).copied())
            .unwrap_or(true)
    };

    // Pass 1a: register struct, enum, trait, and effect names
    for &(idx, item) in &flat_items {
        match item {
            Item::Struct(s) => {
                if structs.contains_key(&s.name) {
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
                    if !s.generics.is_empty() {
                        env.struct_generics.insert(
                            s.name.clone(),
                            s.generics.iter().map(generic_param_name).collect(),
                        );
                    }
                    if matches!(s.kind, StructKind::Tuple(_)) {
                        env.struct_is_tuple.insert(s.name.clone(), true);
                    }
                }
            }
            Item::Enum(e) => {
                if !env.enums.contains_key(&e.name) {
                    env.enums.insert(
                        e.name.clone(),
                        EnumInfo {
                            name: e.name.clone(),
                            generics: e.generics.iter().map(generic_param_name).collect(),
                            variants: Vec::new(),
                            span: e.span,
                        },
                    );
                }
            }
            Item::Trait(t) => {
                env.traits.insert(t.name.clone(), t.clone());
            }
            Item::Effect(ef) => {
                env.effects.insert(
                    ef.name.clone(),
                    EffectInfo {
                        name: ef.name.clone(),
                        generics: ef.generics.iter().map(generic_param_name).collect(),
                        operations: HashMap::new(),
                        span: ef.span,
                    },
                );
            }
            _ => {}
        }
    }

    // Pass 1a.5: resolve type aliases
    for &(idx, item) in &flat_items {
        if let Item::TypeAlias(ta) = item {
            let tparams: Vec<String> = ta.generics.iter().map(generic_param_name).collect();
            match resolve_type_in_ctx(&ta.ty, &structs, &env, &tparams, None, None) {
                Ok(ty) => {
                    env.type_aliases.insert(ta.name.clone(), ty);
                }
                Err(e) => {
                    if should_report(idx) {
                        errors.push(e);
                    }
                }
            }
        }
    }

    // Pass 1b: resolve struct field types, enum variant types, and effect operations
    for &(idx, item) in &flat_items {
        match item {
            Item::Struct(s) => {
                let tparams: Vec<String> = s.generics.iter().map(generic_param_name).collect();
                let mut resolved_fields = Vec::new();
                let mut field_spans = HashMap::new();
                if let StructKind::Tuple(tys) = &s.kind {
                    for (i, t) in tys.iter().enumerate() {
                        let fname = i.to_string();
                        field_spans.insert(fname.clone(), t.span);
                        match resolve_type_in_ctx(t, &structs, &env, &tparams, None, None) {
                            Ok(ty) => resolved_fields.push((fname, ty)),
                            Err(e) => {
                                if should_report(idx) {
                                    errors.push(e);
                                }
                            }
                        }
                    }
                } else {
                    for field in &s.fields {
                        field_spans.insert(field.name.clone(), field.span);
                        match resolve_type_in_ctx(&field.ty, &structs, &env, &tparams, None, None) {
                            Ok(ty) => resolved_fields.push((field.name.clone(), ty)),
                            Err(e) => {
                                if should_report(idx) {
                                    errors.push(e);
                                }
                            }
                        }
                    }
                }
                if let Some(info) = structs.get_mut(&s.name) {
                    info.fields = resolved_fields;
                    info.field_spans = field_spans;
                }
            }
            Item::Enum(e) => {
                let tparams: Vec<String> = e.generics.iter().map(generic_param_name).collect();
                let mut variants = Vec::new();
                for (tag_idx, v) in e.variants.iter().enumerate() {
                    match &v.kind {
                        VariantKind::Unit => variants.push(EnumVariantInfo {
                            name: v.name.clone(),
                            tag: tag_idx as i64,
                            fields: Vec::new(),
                            tuple_fields: Vec::new(),
                            struct_fields: Vec::new(),
                            is_struct: false,
                            is_tuple: false,
                        }),
                        VariantKind::Tuple(tys) => {
                            let mut fields = Vec::new();
                            let mut named_fields = Vec::new();
                            for (fi, t) in tys.iter().enumerate() {
                                match resolve_type_in_ctx(t, &structs, &env, &tparams, None, None) {
                                    Ok(rt) => {
                                        named_fields.push((format!("_{}", fi), rt.clone()));
                                        fields.push(rt);
                                    }
                                    Err(err) => {
                                        if should_report(idx) {
                                            errors.push(err);
                                        }
                                        named_fields.push((format!("_{}", fi), Type::Error));
                                        fields.push(Type::Error);
                                    }
                                }
                            }
                            variants.push(EnumVariantInfo {
                                name: v.name.clone(),
                                tag: tag_idx as i64,
                                fields: named_fields,
                                tuple_fields: fields,
                                struct_fields: Vec::new(),
                                is_struct: false,
                                is_tuple: true,
                            });
                        }
                        VariantKind::Struct(fs) => {
                            let mut fields = Vec::new();
                            for f in fs {
                                match resolve_type_in_ctx(&f.ty, &structs, &env, &tparams, None, None)
                                {
                                    Ok(rt) => fields.push((f.name.clone(), rt)),
                                    Err(err) => {
                                        if should_report(idx) {
                                            errors.push(err);
                                        }
                                        fields.push((f.name.clone(), Type::Error));
                                    }
                                }
                            }
                            variants.push(EnumVariantInfo {
                                name: v.name.clone(),
                                tag: tag_idx as i64,
                                fields: fields.clone(),
                                tuple_fields: Vec::new(),
                                struct_fields: fields,
                                is_struct: true,
                                is_tuple: false,
                            });
                        }
                    }
                }
                if let Some(info) = env.enums.get_mut(&e.name) {
                    info.variants = variants;
                }
            }
            Item::Effect(ef) => {
                let ef_tparams: Vec<String> = ef.generics.iter().map(generic_param_name).collect();
                let mut ops = HashMap::new();
                for op in &ef.operations {
                    let mut tparams = ef_tparams.clone();
                    for g in &op.generics {
                        let gname = generic_param_name(g);
                        if !tparams.contains(&gname) {
                            tparams.push(gname);
                        }
                    }
                    let mut params = Vec::new();
                    for p in &op.params {
                        match resolve_type_in_ctx(&p.ty, &structs, &env, &tparams, None, None) {
                            Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                            Err(err) => {
                                if should_report(idx) {
                                    errors.push(err);
                                }
                            }
                        }
                    }
                    let return_type = match &op.return_type {
                        Some(rt) => match resolve_type_in_ctx(rt, &structs, &env, &tparams, None, None)
                        {
                            Ok(ty) => ty,
                            Err(err) => {
                                if should_report(idx) {
                                    errors.push(err);
                                }
                                Type::Unit
                            }
                        },
                        None => Type::Unit,
                    };
                    ops.insert(
                        op.name.clone(),
                        FnSig {
                            name: op.name.clone(),
                            is_unsafe: op.is_unsafe,
                            is_extern: false,
                            extern_abi: None,
                            is_async: op.is_async,
                            params,
                            return_type,
                            multiversion: None,
                            fast_math: false,
                            span: op.span,
                        },
                    );
                }
                if let Some(info) = env.effects.get_mut(&ef.name) {
                    info.operations = ops;
                }
            }
            _ => {}
        }
    }

    // Pass 1b.5: validate struct layout attributes (@layout(SoA), @repr(C), @align(N))
    for &(_, item) in &flat_items {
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

    // Pass 1c: resolve function signatures, consts, statics, trait impls, and impl blocks
    for &(idx, item) in &flat_items {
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
            let tparams: Vec<String> = f.generics.iter().map(generic_param_name).collect();
            if !tparams.is_empty() {
                env.fn_generics.insert(f.name.clone(), tparams.clone());
            }
            let mut mbounds: HashMap<String, std::collections::HashSet<MarkerTrait>> = HashMap::new();
            for gp in &f.generics {
                if let GenericParam::Type { name, bounds, .. } = gp {
                    for bpath in bounds {
                        match bpath.last().map(|s| s.as_str()) {
                            Some("Send") => {
                                mbounds.entry(name.clone()).or_default().insert(MarkerTrait::Send);
                            }
                            Some("Sync") => {
                                mbounds.entry(name.clone()).or_default().insert(MarkerTrait::Sync);
                            }
                            _ => {}
                        }
                    }
                }
            }
            for (tp_name, bounds) in &f.where_bounds {
                for bpath in bounds {
                    match bpath.last().map(|s| s.as_str()) {
                        Some("Send") => {
                            mbounds.entry(tp_name.clone()).or_default().insert(MarkerTrait::Send);
                        }
                        Some("Sync") => {
                            mbounds.entry(tp_name.clone()).or_default().insert(MarkerTrait::Sync);
                        }
                        _ => {}
                    }
                }
            }
            if !mbounds.is_empty() {
                env.fn_marker_bounds.insert(f.name.clone(), mbounds);
            }
            let mut params = Vec::new();
            for p in &f.params {
                match resolve_type_in_ctx(&p.ty, &structs, &env, &tparams, None, None) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            let mut return_type = match &f.return_type {
                Some(rt) => match resolve_type_in_ctx(rt, &structs, &env, &tparams, None, None) {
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
            if !f.fails.is_empty() {
                let mut fail_tys = Vec::new();
                for ft in &f.fails {
                    match resolve_type_in_ctx(ft, &structs, &env, &tparams, None, None) {
                        Ok(ty) => fail_tys.push(ty),
                        Err(e) => {
                            if should_report(idx) {
                                errors.push(e);
                            }
                        }
                    }
                }
                let canonical = canonicalize_fail_types(&fail_tys);
                if !canonical.is_empty() {
                    return_type = synthesize_fails_result_enum(
                        &return_type,
                        &canonical,
                        &mut env.enums,
                        &mut env.fails_result_enums,
                        f.span,
                    );
                }
                env.fn_fails.insert(f.name.clone(), canonical);
            }
            if !f.needs.is_empty() {
                env.fn_needs.insert(
                    f.name.clone(),
                    f.needs
                        .iter()
                        .filter_map(|p| p.last().cloned())
                        .collect(),
                );
            }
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
                    "inline" | "cold" | "hot" => {}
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
                        if (attr.args.len() != 1 || attr.args[0] != "test")
                            && should_report(idx) {
                                errors.push(Diagnostic::error(
                                    "E0237",
                                    "only `#[cfg(test)]` is supported in `#[cfg(...)]`",
                                    attr.span,
                                ));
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
                match resolve_type_in_ctx(&p.ty, &structs, &env, &[], None, None) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            let return_type = match &ef.return_type {
                Some(rt) => match resolve_type_in_ctx(rt, &structs, &env, &[], None, None) {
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
            let ty = match resolve_type_in_ctx(&st.ty, &structs, &env, &[], None, None) {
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
                    is_const: false,
                    ty,
                    init_value: None,
                    span: st.span,
                },
            );
        } else if let Item::Const(c) = item {
            let ty = match resolve_type_in_ctx(&c.ty, &structs, &env, &[], None, None) {
                Ok(t) => t,
                Err(e) => {
                    if should_report(idx) {
                        errors.push(e);
                    }
                    Type::I64
                }
            };
            statics.insert(
                c.name.clone(),
                StaticInfo {
                    name: c.name.clone(),
                    mutable: false,
                    is_const: true,
                    ty,
                    init_value: None,
                    span: c.span,
                },
            );
        } else if let Item::Impl(imp) = item {
            let impl_tparams: Vec<String> = imp.generics.iter().map(generic_param_name).collect();
            let self_ty = resolve_type_in_ctx(&imp.target_type, &structs, &env, &impl_tparams, None, None)
                .unwrap_or(Type::Error);
            let target_name = extract_type_name(&imp.target_type).unwrap_or_else(|| self_ty.to_string());
            let mut assoc_map: HashMap<String, Type> = HashMap::new();
            for ta in &imp.assoc_types {
                if let Ok(resolved) =
                    resolve_type_in_ctx(&ta.ty, &structs, &env, &impl_tparams, Some(&self_ty), None)
                {
                    assoc_map.insert(ta.name.clone(), resolved);
                }
            }
            // Validate required trait methods if trait is declared locally
            if let Some(tref) = &imp.trait_ref {
                if let Some(tname) = extract_type_name(tref) {
                    if let Some(tdef) = env.traits.get(&tname) {
                        for tm in &tdef.methods {
                            if tm.default_body.is_none()
                                && !imp.methods.iter().any(|m| m.name == tm.sig.name)
                                && should_report(idx) {
                                    errors.push(Diagnostic::error(
                                        "E0246",
                                        format!(
                                            "missing required method `{}` in `impl {} for {}`",
                                            tm.sig.name, tname, target_name
                                        ),
                                        imp.span,
                                    ));
                                }
                        }
                    }
                }
            }
            for m in &imp.methods {
                let mut m_tparams = impl_tparams.clone();
                for g in &m.generics {
                    let gname = generic_param_name(g);
                    if !m_tparams.contains(&gname) {
                        m_tparams.push(gname);
                    }
                }
                let mut params = Vec::new();
                for p in &m.params {
                    match resolve_type_in_ctx(
                        &p.ty,
                        &structs,
                        &env,
                        &m_tparams,
                        Some(&self_ty),
                        Some(&assoc_map),
                    ) {
                        Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                        Err(e) => {
                            if should_report(idx) {
                                errors.push(e);
                            }
                        }
                    }
                }
                let mut return_type = match &m.return_type {
                    Some(rt) => match resolve_type_in_ctx(
                        rt,
                        &structs,
                        &env,
                        &m_tparams,
                        Some(&self_ty),
                        Some(&assoc_map),
                    ) {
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
                if !m.fails.is_empty() {
                    let mut fail_tys = Vec::new();
                    for ft in &m.fails {
                        match resolve_type_in_ctx(
                            ft,
                            &structs,
                            &env,
                            &m_tparams,
                            Some(&self_ty),
                            Some(&assoc_map),
                        ) {
                            Ok(ty) => fail_tys.push(ty),
                            Err(e) => {
                                if should_report(idx) {
                                    errors.push(e);
                                }
                            }
                        }
                    }
                    let canonical = canonicalize_fail_types(&fail_tys);
                    if !canonical.is_empty() {
                        return_type = synthesize_fails_result_enum(
                            &return_type,
                            &canonical,
                            &mut env.enums,
                            &mut env.fails_result_enums,
                            m.span,
                        );
                    }
                    env.impl_method_fails
                        .insert((target_name.clone(), m.name.clone()), canonical);
                }
                let m_sig = FnSig {
                    name: m.name.clone(),
                    is_unsafe: m.is_unsafe,
                    is_extern: false,
                    extern_abi: None,
                    is_async: m.is_async,
                    params,
                    return_type,
                    multiversion: None,
                    fast_math: false,
                    span: m.span,
                };
                if !m.needs.is_empty() {
                    let needs: Vec<String> = m
                        .needs
                        .iter()
                        .filter_map(|p| p.last().cloned())
                        .collect();
                    env.impl_method_needs
                        .insert((target_name.clone(), m.name.clone()), needs);
                }
                env.impl_methods
                    .insert((target_name.clone(), m.name.clone()), m_sig);
            }
            // Validate & record `impl Effect for Handler` if `trait_ref` resolves to a declared effect
            if let Some(tref) = &imp.trait_ref {
                if let Some(ename) = extract_type_name(tref) {
                    if let Some(eff_info) = env.effects.get(&ename).cloned() {
                        let mut eff_subst = HashMap::new();
                        if let TypeExprKind::Generic { args, .. } = &tref.kind {
                            let resolved_args: Vec<Type> = args
                                .iter()
                                .filter_map(|a| match a {
                                    TypeArg::Type(te) => resolve_type_in_ctx(
                                        te,
                                        &structs,
                                        &env,
                                        &impl_tparams,
                                        Some(&self_ty),
                                        Some(&assoc_map),
                                    )
                                    .ok(),
                                    TypeArg::ConstInt(_) => None,
                                })
                                .collect();
                            for (gp, arg_ty) in eff_info.generics.iter().zip(resolved_args.iter()) {
                                eff_subst.insert(gp.clone(), arg_ty.clone());
                            }
                        }
                        let impl_method_sigs: Vec<(String, String, FnSig, Span)> = imp
                            .methods
                            .iter()
                            .filter_map(|m| {
                                env.impl_methods
                                    .get(&(target_name.clone(), m.name.clone()))
                                    .map(|sig| {
                                        (
                                            m.name.clone(),
                                            format!("{}__{}__{}", target_name, ename, m.name),
                                            sig.clone(),
                                            m.span,
                                        )
                                    })
                            })
                            .collect();
                        validate_and_record_effect_impl(
                            &target_name,
                            &ename,
                            &eff_subst,
                            &impl_method_sigs,
                            imp.span,
                            &mut env,
                            &mut errors,
                            should_report(idx),
                        );
                    }
                }
            }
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
            if let std::collections::hash_map::Entry::Vacant(e) = trait_impls.entry(key) {
                e.insert(TraitImplInfo {
                        is_unsafe: ti.is_unsafe,
                        is_negative: ti.is_negative,
                        span: ti.span,
                    });
            } else {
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
            }
        }
    }

    // Validate and record effect impls that were lowered to mangled functions by `lower.rs`
    for le in &lowered_effect_impls {
        let mut eff_subst = HashMap::new();
        if let Some(eff_info) = env.effects.get(&le.effect_name) {
            for (gp, te) in eff_info.generics.iter().zip(le.effect_type_args.iter()) {
                if let Ok(resolved) = resolve_type_in_ctx(te, &structs, &env, &[], None, None) {
                    eff_subst.insert(gp.clone(), resolved);
                }
            }
        }
        let impl_method_sigs: Vec<(String, String, FnSig, Span)> = le
            .methods
            .iter()
            .filter_map(|(op_name, mangled, mspan)| {
                functions
                    .get(mangled)
                    .map(|sig| (op_name.clone(), mangled.clone(), sig.clone(), *mspan))
            })
            .collect();
        validate_and_record_effect_impl(
            &le.handler_type,
            &le.effect_name,
            &eff_subst,
            &impl_method_sigs,
            le.span,
            &mut env,
            &mut errors,
            true,
        );
    }

    if stop_after_pass1_errors && !errors.is_empty() {
        return (
            TypedProgram {
                structs,
                enums: env.enums,
                functions,
                statics,
                trait_impls,
                expr_types: HashMap::new(),
                pattern_binding_types: HashMap::new(),
                method_resolutions: HashMap::new(),
                method_receiver_modes: HashMap::new(),
                warnings: Vec::new(),
                lowered_program,
                effects: env.effects,
                effect_impls: env.effect_impls,
                fn_needs: env.fn_needs,
                fn_fails: env.fn_fails,
                fails_result_enums: env.fails_result_enums,
                try_catch_err_types: HashMap::new(),
            },
            errors,
        );
    }

    // Pass 1.5: synthesize `__AsyncFrame_<name>` StructInfo for every `async fn`
    // (parameters, return type, local variables, and awaited sub-futures) before Pass 2
    // so `Send`/`Sync` checks on async futures inspect all captured types.
    let mut synthesized_frames: Vec<(String, StructInfo)> = Vec::new();
    for &(_, item) in &flat_items {
        if let Item::Function(f) = item {
            if !f.is_async {
                continue;
            }
            let Some(sig) = functions.get(&f.name) else {
                continue;
            };
            let mut collector = FnChecker::new_with_env(
                &structs,
                &functions,
                &statics,
                &trait_impls,
                Some(&env),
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

    // Pass 2: check static/const initializers, and package impl methods + free functions
    // into a unified parallel work queue.
    let mut expr_types: HashMap<(ModuleId, LocalExprId), Type> = HashMap::new();
    let mut pattern_binding_types = HashMap::new();
    let mut method_resolutions: HashMap<(ModuleId, LocalExprId), (String, Option<bool>)> =
        HashMap::new();
    let mut method_receiver_modes: HashMap<(ModuleId, LocalExprId), ReceiverMode> = HashMap::new();
    let mut warnings = Vec::new();

    struct ImplMethodCtx {
        self_ty: Type,
        target_name: String,
        impl_tparams: Vec<String>,
        assoc_map: HashMap<String, Type>,
    }
    enum BodyWorkItem<'a> {
        Function(&'a FnDef),
        ImplMethod { method: &'a FnDef, ctx_idx: usize },
    }

    let mut impl_contexts: Vec<ImplMethodCtx> = Vec::new();
    let mut work_items: Vec<BodyWorkItem<'_>> = Vec::new();
    let mut try_catch_err_types: HashMap<(ModuleId, LocalExprId), Type> = HashMap::new();
    let mut extra_synthesized_enums: HashMap<String, EnumInfo> = HashMap::new();

    let mut const_inits: HashMap<String, &Expr> = HashMap::new();
    for &(_, item) in &flat_items {
        if let Item::Const(c) = item {
            const_inits.insert(c.name.clone(), &c.init);
        }
    }
    let mut evaluated_statics: Vec<(String, ConstValue)> = Vec::new();

    for &(idx, item) in &flat_items {
        if let Item::Static(st) = item {
            if let Some(info) = statics.get(&st.name) {
                if should_report(idx) {
                    let mut checker = FnChecker::new_with_env(
                        &structs,
                        &functions,
                        &statics,
                        &trait_impls,
                        Some(&env),
                        "",
                        false,
                    );
                    if !info.ty.is_error() {
                        let empty_tpb = HashMap::new();
                        let cctx = ConcurrencyCtx {
                            structs: &structs,
                            enums: &env.enums,
                            trait_impls: &trait_impls,
                            struct_generics: &env.struct_generics,
                            type_param_bounds: &empty_tpb,
                        };
                        if let Err(violation) = check_type_sync(&info.ty, &cctx) {
                            checker.errors.push(build_trait_violation_diagnostic(
                                &format!("static {}", st.name),
                                &info.ty,
                                &violation,
                                st.span,
                            ));
                        }
                    }
                    let init_ty = checker.check_expr(&st.init, Some(&info.ty));
                    if !types_compatible(&init_ty, &info.ty) {
                        checker.errors.push(Diagnostic::error(
                            "E0205",
                            format!(
                                "type mismatch in `static {}`: expected `{}`, found `{}`",
                                st.name, info.ty, init_ty
                            ),
                            st.init.span,
                        ));
                    } else if !info.ty.is_error() && !init_ty.is_error() {
                        let mut visiting = HashSet::new();
                        match eval_const_expr(
                            &st.init,
                            &info.ty,
                            &statics,
                            &const_inits,
                            &mut visiting,
                        ) {
                            Ok(val) => evaluated_statics.push((st.name.clone(), val)),
                            Err(e) => {
                                checker.errors.push(Diagnostic::error(
                                    "E0266",
                                    format!("invalid initializer for `static {}`: {}", st.name, e),
                                    st.init.span,
                                ));
                            }
                        }
                    }
                    expr_types.extend(checker.expr_types);
                    pattern_binding_types.extend(checker.pattern_binding_types);
                    method_resolutions.extend(checker.method_resolutions);
                    method_receiver_modes.extend(checker.method_receiver_modes);
                    warnings.extend(checker.warnings);
                    errors.extend(checker.errors);
                } else if !info.ty.is_error() {
                    let mut visiting = HashSet::new();
                    if let Ok(val) = eval_const_expr(
                        &st.init,
                        &info.ty,
                        &statics,
                        &const_inits,
                        &mut visiting,
                    ) {
                        evaluated_statics.push((st.name.clone(), val));
                    }
                }
            }
        } else if let Item::Const(c) = item {
            if let Some(info) = statics.get(&c.name) {
                if should_report(idx) {
                    let mut checker = FnChecker::new_with_env(
                        &structs,
                        &functions,
                        &statics,
                        &trait_impls,
                        Some(&env),
                        "",
                        false,
                    );
                    let init_ty = checker.check_expr(&c.init, Some(&info.ty));
                    if !types_compatible(&init_ty, &info.ty) {
                        checker.errors.push(Diagnostic::error(
                            "E0205",
                            format!(
                                "type mismatch in `const {}`: expected `{}`, found `{}`",
                                c.name, info.ty, init_ty
                            ),
                            c.init.span,
                        ));
                    } else if !info.ty.is_error() && !init_ty.is_error() {
                        let mut visiting = HashSet::new();
                        visiting.insert(c.name.clone());
                        match eval_const_expr(
                            &c.init,
                            &info.ty,
                            &statics,
                            &const_inits,
                            &mut visiting,
                        ) {
                            Ok(val) => evaluated_statics.push((c.name.clone(), val)),
                            Err(e) => {
                                checker.errors.push(Diagnostic::error(
                                    "E0266",
                                    format!("invalid initializer for `const {}`: {}", c.name, e),
                                    c.init.span,
                                ));
                            }
                        }
                    }
                    expr_types.extend(checker.expr_types);
                    pattern_binding_types.extend(checker.pattern_binding_types);
                    method_resolutions.extend(checker.method_resolutions);
                    method_receiver_modes.extend(checker.method_receiver_modes);
                    warnings.extend(checker.warnings);
                    errors.extend(checker.errors);
                } else if !info.ty.is_error() {
                    let mut visiting = HashSet::new();
                    visiting.insert(c.name.clone());
                    if let Ok(val) = eval_const_expr(
                        &c.init,
                        &info.ty,
                        &statics,
                        &const_inits,
                        &mut visiting,
                    ) {
                        evaluated_statics.push((c.name.clone(), val));
                    }
                }
            }
        } else if let Item::Impl(imp) = item {
            if should_report(idx) && !imp.methods.is_empty() {
                let impl_tparams: Vec<String> = imp.generics.iter().map(generic_param_name).collect();
                let self_ty = resolve_type_in_ctx(&imp.target_type, &structs, &env, &impl_tparams, None, None)
                    .unwrap_or(Type::Error);
                let target_name = extract_type_name(&imp.target_type).unwrap_or_else(|| self_ty.to_string());
                let mut assoc_map: HashMap<String, Type> = HashMap::new();
                for ta in &imp.assoc_types {
                    if let Ok(resolved) =
                        resolve_type_in_ctx(&ta.ty, &structs, &env, &impl_tparams, Some(&self_ty), None)
                    {
                        assoc_map.insert(ta.name.clone(), resolved);
                    }
                }
                let ctx_idx = impl_contexts.len();
                impl_contexts.push(ImplMethodCtx {
                    self_ty,
                    target_name,
                    impl_tparams,
                    assoc_map,
                });
                for m in &imp.methods {
                    work_items.push(BodyWorkItem::ImplMethod { method: m, ctx_idx });
                }
            }
        } else if let Item::Function(f) = item {
            if should_report(idx) {
                work_items.push(BodyWorkItem::Function(f));
            }
        }
    }

    for (name, val) in evaluated_statics {
        if let Some(info) = statics.get_mut(&name) {
            info.init_value = Some(val);
        }
    }

    let mut fn_inferred_effect_args: HashMap<String, HashMap<String, HashMap<String, Type>>> =
        HashMap::new();

    let check_work_item_with_checker = |checker: &mut FnChecker<'_>,
                                        item: &BodyWorkItem<'_>,
                                        impl_ctxs: &[ImplMethodCtx],
                                        env_ref: &TypeEnv,
                                        local_inferred_eff_args: &mut HashMap<
                                            String,
                                            HashMap<String, HashMap<String, Type>>,
                                        >| {
        match item {
            BodyWorkItem::Function(f) => {
                checker.reset_for_fn(&f.name, f.is_unsafe);
                checker.check_fn(f);
                if !checker.inferred_needs_effect_args.is_empty() {
                    local_inferred_eff_args.insert(
                        f.name.clone(),
                        std::mem::take(&mut checker.inferred_needs_effect_args),
                    );
                }
            }
            BodyWorkItem::ImplMethod { method: m, ctx_idx } => {
                let ctx = &impl_ctxs[*ctx_idx];
                checker.reset_for_fn(&m.name, m.is_unsafe);
                // Seed method available effects strictly from `m.needs` (not top-level `env.fn_needs`)
                checker.active_effects = m
                    .needs
                    .iter()
                    .filter_map(|p| p.last().cloned())
                    .map(|eff_name| (eff_name, ActiveEffectBinding::from_needs()))
                    .collect();
                checker.current_fails = env_ref
                    .impl_method_fails
                    .get(&(ctx.target_name.clone(), m.name.clone()))
                    .cloned()
                    .unwrap_or_default();
                checker.self_type = Some(ctx.self_ty.clone());
                checker.assoc_types = ctx.assoc_map.clone();
                for g in &ctx.impl_tparams {
                    checker.type_params.push(g.clone());
                }
                for g in &m.generics {
                    let gname = generic_param_name(g);
                    if !checker.type_params.contains(&gname) {
                        checker.type_params.push(gname);
                    }
                }
                if let Some(sig) = env_ref.impl_methods.get(&(ctx.target_name.clone(), m.name.clone())) {
                    checker.expected_return = match &sig.return_type {
                        Type::Enum(en) => env_ref
                            .fails_result_enums
                            .get(en)
                            .map(|(ok_ty, _)| ok_ty.clone())
                            .unwrap_or_else(|| sig.return_type.clone()),
                        other => other.clone(),
                    };
                    checker.in_async_fn = sig.is_async;
                    checker.check_method(m, sig);
                }
            }
        }
    };

    if work_items.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(work_items.len());
        let chunk_size = work_items.len().div_ceil(num_threads);
        type ParallelCheckChunkResult = (
            HashMap<(ModuleId, LocalExprId), Type>,
            HashMap<(Span, String), Type>,
            HashMap<(ModuleId, LocalExprId), (String, Option<bool>)>,
            HashMap<(ModuleId, LocalExprId), ReceiverMode>,
            HashMap<(ModuleId, LocalExprId), Type>,
            HashMap<String, EnumInfo>,
            HashMap<String, HashMap<String, HashMap<String, Type>>>,
            Vec<Diagnostic>,
            Vec<Diagnostic>,
        );
        let results: Vec<ParallelCheckChunkResult> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in work_items.chunks(chunk_size) {
                let impl_ctxs_ref = &impl_contexts;
                let structs_ref = &structs;
                let funcs_ref = &functions;
                let statics_ref = &statics;
                let impls_ref = &trait_impls;
                let env_ref = &env;
                let check_fn_ref = &check_work_item_with_checker;
                handles.push(scope.spawn(move || {
                    let mut checker = FnChecker::new_with_env(
                        structs_ref,
                        funcs_ref,
                        statics_ref,
                        impls_ref,
                        Some(env_ref),
                        "",
                        false,
                    );
                    checker.expr_types.reserve(chunk.len() * 16);
                    let mut local_inferred_eff_args = HashMap::new();
                    for item in chunk {
                        check_fn_ref(
                            &mut checker,
                            item,
                            impl_ctxs_ref,
                            env_ref,
                            &mut local_inferred_eff_args,
                        );
                    }
                    (
                        checker.expr_types,
                        checker.pattern_binding_types,
                        checker.method_resolutions,
                        checker.method_receiver_modes,
                        checker.try_catch_err_types,
                        checker.synthesized_enums,
                        local_inferred_eff_args,
                        checker.warnings,
                        checker.errors,
                    )
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let total_exprs: usize = results.iter().map(|r| r.0.len()).sum();
        expr_types.reserve(total_exprs);
        for (lt, lp, lm, lrm, lte, lse, lie, lw, le) in results {
            expr_types.extend(lt);
            pattern_binding_types.extend(lp);
            method_resolutions.extend(lm);
            method_receiver_modes.extend(lrm);
            try_catch_err_types.extend(lte);
            extra_synthesized_enums.extend(lse);
            fn_inferred_effect_args.extend(lie);
            warnings.extend(lw);
            errors.extend(le);
        }
    } else {
        let mut checker = FnChecker::new_with_env(
            &structs,
            &functions,
            &statics,
            &trait_impls,
            Some(&env),
            "",
            false,
        );
        for item in &work_items {
            check_work_item_with_checker(
                &mut checker,
                item,
                &impl_contexts,
                &env,
                &mut fn_inferred_effect_args,
            );
        }
        expr_types.extend(checker.expr_types);
        pattern_binding_types.extend(checker.pattern_binding_types);
        method_resolutions.extend(checker.method_resolutions);
        method_receiver_modes.extend(checker.method_receiver_modes);
        try_catch_err_types.extend(checker.try_catch_err_types);
        extra_synthesized_enums.extend(checker.synthesized_enums);
        warnings.extend(checker.warnings);
        errors.extend(checker.errors);
    }
    for (ename, einfo) in extra_synthesized_enums {
        env.enums.entry(ename).or_insert(einfo);
    }

    // Also check Send/Sync bounds on generic function definitions prior to monomorphization
    // so unbounded `Type::TypeParam` sends are rejected at the generic definition site.
    if lowered_program.is_some() {
        let mut orig_flat: Vec<(usize, &Item)> = Vec::new();
        flatten_program_items(&orig_program.items, &mut orig_flat, None);
        for &(_, item) in &orig_flat {
            if let Item::Function(f) = item {
                if f.generics.is_empty() {
                    continue;
                }
                let tparams: Vec<String> = f.generics.iter().map(generic_param_name).collect();
                let mut mbounds: HashMap<String, std::collections::HashSet<MarkerTrait>> =
                    HashMap::new();
                for gp in &f.generics {
                    if let GenericParam::Type { name, bounds, .. } = gp {
                        for bpath in bounds {
                            match bpath.last().map(|s| s.as_str()) {
                                Some("Send") => {
                                    mbounds
                                        .entry(name.clone())
                                        .or_default()
                                        .insert(MarkerTrait::Send);
                                }
                                Some("Sync") => {
                                    mbounds
                                        .entry(name.clone())
                                        .or_default()
                                        .insert(MarkerTrait::Sync);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                for (tp_name, bounds) in &f.where_bounds {
                    for bpath in bounds {
                        match bpath.last().map(|s| s.as_str()) {
                            Some("Send") => {
                                mbounds
                                    .entry(tp_name.clone())
                                    .or_default()
                                    .insert(MarkerTrait::Send);
                            }
                            Some("Sync") => {
                                mbounds
                                    .entry(tp_name.clone())
                                    .or_default()
                                    .insert(MarkerTrait::Sync);
                            }
                            _ => {}
                        }
                    }
                }
                let mut checker = FnChecker::new_with_env(
                    &structs,
                    &functions,
                    &statics,
                    &trait_impls,
                    Some(&env),
                    &f.name,
                    f.is_unsafe,
                );
                checker.type_params = tparams.clone();
                checker.type_param_bounds = mbounds;
                checker.scopes.push(HashMap::new());
                for p in &f.params {
                    let pty = resolve_type_in_ctx(&p.ty, &structs, &env, &tparams, None, None)
                        .unwrap_or(Type::Error);
                    checker.insert(p.name.clone(), pty);
                }
                checker.check_block(&f.body, None);
                checker.scopes.pop();
                for d in checker.errors {
                    if matches!(d.code, "E0601" | "E0602") {
                        errors.push(d);
                    }
                }
            }
        }
    }

    if errors.is_empty() {
        check_effect_mono_recursion_depth(
            program,
            &expr_types,
            &env,
            &fn_inferred_effect_args,
            &mut errors,
        );
    }

    (
        TypedProgram {
            structs,
            enums: env.enums,
            functions,
            statics,
            trait_impls,
            expr_types,
            pattern_binding_types,
            method_resolutions,
            method_receiver_modes,
            warnings,
            lowered_program,
            effects: env.effects,
            effect_impls: env.effect_impls,
            fn_needs: env.fn_needs,
            fn_fails: env.fn_fails,
            fails_result_enums: env.fails_result_enums,
            try_catch_err_types,
        },
        errors,
    )
}

const MAX_EFFECT_MONO_DEPTH: usize = 32;

fn check_effect_mono_recursion_depth(
    program: &Program,
    expr_types: &HashMap<(ModuleId, LocalExprId), Type>,
    env: &TypeEnv,
    fn_inferred_effect_args: &HashMap<String, HashMap<String, HashMap<String, Type>>>,
    errors: &mut Vec<Diagnostic>,
) {
    if env.fn_needs.is_empty() {
        return;
    }
    let mut fn_defs: HashMap<&str, &FnDef> = HashMap::new();
    for item in &program.items {
        if let Item::Function(f) = item {
            fn_defs.insert(f.name.as_str(), f);
        }
    }
    struct MonoWalkCtx<'a> {
        fn_defs: &'a HashMap<&'a str, &'a FnDef>,
        expr_types: &'a HashMap<(ModuleId, LocalExprId), Type>,
        env: &'a TypeEnv,
        fn_inferred_effect_args: &'a HashMap<String, HashMap<String, HashMap<String, Type>>>,
    }

    fn walk_block<'a>(
        block: &'a Block,
        handlers: &HashMap<String, String>,
        depth: usize,
        ctx: &MonoWalkCtx<'a>,
        visited: &mut HashSet<(String, Vec<(String, String)>)>,
        errors: &mut Vec<Diagnostic>,
    ) {
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::Let { init, .. } | StmtKind::LetPat { init, .. } => {
                    walk_expr(init, handlers, depth, ctx, visited, errors);
                }
                StmtKind::Assign { target, value } => {
                    walk_expr(target, handlers, depth, ctx, visited, errors);
                    walk_expr(value, handlers, depth, ctx, visited, errors);
                }
                StmtKind::Expr(e) => {
                    walk_expr(e, handlers, depth, ctx, visited, errors);
                }
                StmtKind::If {
                    cond,
                    then_block,
                    else_block,
                } => {
                    walk_expr(cond, handlers, depth, ctx, visited, errors);
                    walk_block(then_block, handlers, depth, ctx, visited, errors);
                    if let Some(eb) = else_block {
                        walk_block(eb, handlers, depth, ctx, visited, errors);
                    }
                }
                StmtKind::While { cond, body } => {
                    walk_expr(cond, handlers, depth, ctx, visited, errors);
                    walk_block(body, handlers, depth, ctx, visited, errors);
                }
                StmtKind::For { iter, body, .. } => {
                    walk_expr(iter, handlers, depth, ctx, visited, errors);
                    walk_block(body, handlers, depth, ctx, visited, errors);
                }
                StmtKind::Loop { body } | StmtKind::Scope { body } => {
                    walk_block(body, handlers, depth, ctx, visited, errors);
                }
                StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => {
                    walk_expr(e, handlers, depth, ctx, visited, errors);
                }
                _ => {}
            }
        }
        if let Some(t) = &block.tail_expr {
            walk_expr(t, handlers, depth, ctx, visited, errors);
        }
    }

    fn walk_expr<'a>(
        expr: &'a Expr,
        handlers: &HashMap<String, String>,
        depth: usize,
        ctx: &MonoWalkCtx<'a>,
        visited: &mut HashSet<(String, Vec<(String, String)>)>,
        errors: &mut Vec<Diagnostic>,
    ) {
        match &expr.kind {
            ExprKind::Provide { bindings, body } => {
                let mut inner = handlers.clone();
                for (eff_path, be) in bindings {
                    walk_expr(be, handlers, depth, ctx, visited, errors);
                    if let Some(ename) = eff_path.last() {
                        if let Some((htype, _)) =
                            ctx.expr_types.get(&be.key()).and_then(extract_handler_type_info)
                        {
                            inner.insert(ename.clone(), htype);
                        }
                    }
                }
                walk_block(body, &inner, depth, ctx, visited, errors);
            }
            ExprKind::Call { callee, args, .. } => {
                for a in args {
                    walk_expr(a, handlers, depth, ctx, visited, errors);
                }
                if let Some(inferred_by_eff) = ctx.fn_inferred_effect_args.get(callee) {
                    let mut effs: Vec<&String> = inferred_by_eff.keys().collect();
                    effs.sort();
                    for eff in effs {
                        let inferred_args = &inferred_by_eff[eff];
                        if let Some(handler_name) = handlers.get(eff) {
                            if let Some(impl_info) =
                                ctx.env.effect_impls.get(&(handler_name.clone(), eff.clone()))
                            {
                                let mut params: Vec<&String> = inferred_args.keys().collect();
                                params.sort();
                                for tp in params {
                                    if let (Some(inferred_ty), Some(concrete_ty)) =
                                        (inferred_args.get(tp), impl_info.effect_type_args.get(tp))
                                    {
                                        if !types_compatible(inferred_ty, concrete_ty) {
                                            errors.push(Diagnostic::error(
                                                "E0226",
                                                format!(
                                                    "effect `{}` type mismatch in call to `{}`: active handler `{}` implements `{}<{}>`, but `{}` uses `{}` as `{}`",
                                                    eff, callee, handler_name, eff, concrete_ty, callee, tp, inferred_ty
                                                ),
                                                expr.span,
                                            ));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(needed) = ctx.env.fn_needs.get(callee) {
                    if !needed.is_empty() {
                        let mut tuple: Vec<(String, String)> = needed
                            .iter()
                            .filter_map(|e| handlers.get(e).map(|h| (e.clone(), h.clone())))
                            .collect();
                        tuple.sort();
                        tuple.dedup();
                        if tuple.len() == needed.len() {
                            if depth >= MAX_EFFECT_MONO_DEPTH {
                                errors.push(Diagnostic::error(
                                    "E0501",
                                    format!(
                                        "effect monomorphization recursion depth limit ({}) exceeded while specializing `{}`",
                                        MAX_EFFECT_MONO_DEPTH, callee
                                    ),
                                    expr.span,
                                ));
                                return;
                            }
                            let key = (callee.clone(), tuple.clone());
                            if visited.insert(key) {
                                if let Some(callee_def) = ctx.fn_defs.get(callee.as_str()) {
                                    let callee_handlers: HashMap<String, String> =
                                        tuple.into_iter().collect();
                                    walk_block(
                                        &callee_def.body,
                                        &callee_handlers,
                                        depth + 1,
                                        ctx,
                                        visited,
                                        errors,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) | ExprKind::LoopExpr(b) => {
                walk_block(b, handlers, depth, ctx, visited, errors);
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                walk_expr(cond, handlers, depth, ctx, visited, errors);
                walk_block(then_block, handlers, depth, ctx, visited, errors);
                if let Some(eb) = else_branch {
                    walk_expr(eb, handlers, depth, ctx, visited, errors);
                }
            }
            ExprKind::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                walk_block(try_block, handlers, depth, ctx, visited, errors);
                walk_block(catch_block, handlers, depth, ctx, visited, errors);
            }
            ExprKind::Unary { expr: e, .. }
            | ExprKind::Borrow { expr: e, .. }
            | ExprKind::Deref(e)
            | ExprKind::FieldAccess { base: e, .. }
            | ExprKind::Cast { expr: e, .. }
            | ExprKind::TryOp(e)
            | ExprKind::Await(e)
            | ExprKind::Move(e)
            | ExprKind::MutArg(e) => {
                walk_expr(e, handlers, depth, ctx, visited, errors);
            }
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Index {
                base: lhs,
                index: rhs,
            } => {
                walk_expr(lhs, handlers, depth, ctx, visited, errors);
                walk_expr(rhs, handlers, depth, ctx, visited, errors);
            }
            ExprKind::PathCall { args, .. } | ExprKind::ArrayLit(args) => {
                for a in args {
                    walk_expr(a, handlers, depth, ctx, visited, errors);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                walk_expr(receiver, handlers, depth, ctx, visited, errors);
                for a in args {
                    walk_expr(a, handlers, depth, ctx, visited, errors);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                walk_expr(scrutinee, handlers, depth, ctx, visited, errors);
                for arm in arms {
                    if let Some(g) = &arm.guard {
                        walk_expr(g, handlers, depth, ctx, visited, errors);
                    }
                    walk_expr(&arm.body, handlers, depth, ctx, visited, errors);
                }
            }
            _ => {}
        }
    }

    let walk_ctx = MonoWalkCtx {
        fn_defs: &fn_defs,
        expr_types,
        env,
        fn_inferred_effect_args,
    };
    let mut visited = std::collections::HashSet::new();
    for item in &program.items {
        if let Item::Function(f) = item {
            if f.needs.is_empty() {
                walk_block(&f.body, &HashMap::new(), 0, &walk_ctx, &mut visited, errors);
            }
        }
    }
}

fn resolve_named_type(
    name: &str,
    structs: &HashMap<String, StructInfo>,
    span: Span,
) -> Result<Type, Diagnostic> {
    resolve_named_type_in_ctx(name, structs, None, &[], None, None, span)
}

fn resolve_named_type_in_ctx(
    name: &str,
    structs: &HashMap<String, StructInfo>,
    env: Option<&TypeEnv>,
    type_params: &[String],
    self_type: Option<&Type>,
    assoc_types: Option<&HashMap<String, Type>>,
    span: Span,
) -> Result<Type, Diagnostic> {
    if name == "Self" {
        if let Some(st) = self_type {
            return Ok(st.clone());
        }
        return Ok(Type::TypeParam("Self".to_string()));
    }
    if type_params.iter().any(|tp| tp == name) {
        return Ok(Type::TypeParam(name.to_string()));
    }
    if let Some(amap) = assoc_types {
        if let Some(ty) = amap.get(name) {
            return Ok(ty.clone());
        }
    }
    match name {
        "i8" => Ok(Type::I8),
        "u8" => Ok(Type::U8),
        "i16" => Ok(Type::I16),
        "u16" => Ok(Type::U16),
        "i32" => Ok(Type::I32),
        "u32" => Ok(Type::U32),
        "i64" | "isize" => Ok(Type::I64),
        "u64" | "usize" => Ok(Type::U64),
        "f32" => Ok(Type::F32),
        "f64" => Ok(Type::F64),
        "bool" => Ok(Type::Bool),
        "char" => Ok(Type::Char),
        "str" => Ok(Type::Str),
        "String" if structs.contains_key("String") => Ok(Type::Struct("String".to_string())),
        "String" => Ok(Type::Str),
        other if structs.contains_key(other) => Ok(Type::Struct(other.to_string())),
        other if env.is_some_and(|e| e.enums.contains_key(other)) => {
            Ok(Type::Enum(other.to_string()))
        }
        other if env.is_some_and(|e| e.type_aliases.contains_key(other)) => {
            Ok(env.unwrap().type_aliases[other].clone())
        }
        "Option" | "Result" | "Vec" | "Map" | "Set" | "Iter" | "IterMut" | "IntoIter" => {
            Ok(Type::Generic {
                name: name.to_string(),
                args: Vec::new(),
            })
        }
        other => {
            let candidates = PRIMITIVE_TYPE_NAMES
                .iter()
                .copied()
                .chain(structs.keys().map(|s| s.as_str()));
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
    resolve_type_opt_env(ty, structs, None, &[], None, None)
}

fn resolve_type_in_ctx(
    ty: &TypeExpr,
    structs: &HashMap<String, StructInfo>,
    env: &TypeEnv,
    type_params: &[String],
    self_type: Option<&Type>,
    assoc_types: Option<&HashMap<String, Type>>,
) -> Result<Type, Diagnostic> {
    resolve_type_opt_env(ty, structs, Some(env), type_params, self_type, assoc_types)
}

fn resolve_type_opt_env(
    ty: &TypeExpr,
    structs: &HashMap<String, StructInfo>,
    env: Option<&TypeEnv>,
    type_params: &[String],
    self_type: Option<&Type>,
    assoc_types: Option<&HashMap<String, Type>>,
) -> Result<Type, Diagnostic> {
    match &ty.kind {
        TypeExprKind::Unit => Ok(Type::Unit),
        TypeExprKind::Error => Ok(Type::Error),
        TypeExprKind::Named(name) => {
            resolve_named_type_in_ctx(name, structs, env, type_params, self_type, assoc_types, ty.span)
        }
        TypeExprKind::Path(segs) => {
            if segs.len() == 2 && segs[0] == "Self" {
                if let Some(amap) = assoc_types {
                    if let Some(resolved) = amap.get(&segs[1]) {
                        return Ok(resolved.clone());
                    }
                }
                return Ok(Type::TypeParam(format!("Self::{}", segs[1])));
            }
            if let Some(last) = segs.last() {
                resolve_named_type_in_ctx(
                    last,
                    structs,
                    env,
                    type_params,
                    self_type,
                    assoc_types,
                    ty.span,
                )
            } else {
                Ok(Type::Error)
            }
        }
        TypeExprKind::Generic { name, args } => {
            let mut resolved_args = Vec::new();
            for arg in args {
                match arg {
                    TypeArg::Type(t) => resolved_args.push(resolve_type_opt_env(
                        t,
                        structs,
                        env,
                        type_params,
                        self_type,
                        assoc_types,
                    )?),
                    TypeArg::ConstInt(_) => {}
                }
            }
            if name == "Box" && resolved_args.len() == 1 {
                return Ok(Type::Box(Box::new(resolved_args.remove(0))));
            }
            let base_name = name.rsplit("::").next().unwrap_or(name).to_string();
            // Validate base type exists (built-in generics or declared struct/enum/alias)
            let known = matches!(
                base_name.as_str(),
                "Option" | "Result" | "Vec" | "Map" | "Set" | "Iter" | "IterMut" | "IntoIter" | "Range"
            ) || structs.contains_key(&base_name)
                || env.is_some_and(|e| {
                    e.enums.contains_key(&base_name) || e.type_aliases.contains_key(&base_name)
                });
            if !known {
                return Err(Diagnostic::error(
                    "E0202",
                    format!("unknown generic type `{}`", base_name),
                    ty.span,
                ));
            }
            Ok(Type::Generic {
                name: base_name,
                args: resolved_args,
            })
        }
        TypeExprKind::Tuple(elems) => {
            let mut resolved = Vec::new();
            for e in elems {
                resolved.push(resolve_type_opt_env(
                    e,
                    structs,
                    env,
                    type_params,
                    self_type,
                    assoc_types,
                )?);
            }
            Ok(Type::Tuple(resolved))
        }
        TypeExprKind::Slice(inner) => Ok(Type::Slice(Box::new(resolve_type_opt_env(
            inner,
            structs,
            env,
            type_params,
            self_type,
            assoc_types,
        )?))),
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => {
            let mut rp = Vec::new();
            for p in params {
                rp.push(resolve_type_opt_env(
                    p,
                    structs,
                    env,
                    type_params,
                    self_type,
                    assoc_types,
                )?);
            }
            let rr = match ret {
                Some(r) => resolve_type_opt_env(r, structs, env, type_params, self_type, assoc_types)?,
                None => Type::Unit,
            };
            Ok(Type::FnPtr {
                params: rp,
                ret: Box::new(rr),
                effects: Vec::new(),
                is_unsafe: *is_unsafe,
                is_extern: false,
            })
        }
        TypeExprKind::Ref { mutable, inner } => Ok(Type::Ref {
            mutable: *mutable,
            inner: Box::new(resolve_type_opt_env(
                inner,
                structs,
                env,
                type_params,
                self_type,
                assoc_types,
            )?),
        }),
        TypeExprKind::RawPtr { mutable, inner } => Ok(Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(resolve_type_opt_env(
                inner,
                structs,
                env,
                type_params,
                self_type,
                assoc_types,
            )?),
        }),
        TypeExprKind::Box(inner) => Ok(Type::Box(Box::new(resolve_type_opt_env(
            inner,
            structs,
            env,
            type_params,
            self_type,
            assoc_types,
        )?))),
        TypeExprKind::Array { elem, len } => Ok(Type::Array {
            elem: Box::new(resolve_type_opt_env(
                elem,
                structs,
                env,
                type_params,
                self_type,
                assoc_types,
            )?),
            len: *len,
        }),
        TypeExprKind::Simd { elem, lanes } => {
            let elem_ty =
                resolve_type_opt_env(elem, structs, env, type_params, self_type, assoc_types)?;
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

#[derive(Debug, Clone)]
struct ActiveEffectBinding {
    effect_type_args: HashMap<String, Type>,
    handler_type: Option<Type>,
    handler_name: Option<String>,
    handler_span: Option<Span>,
    from_needs: bool,
}

impl ActiveEffectBinding {
    fn from_needs() -> Self {
        Self {
            effect_type_args: HashMap::new(),
            handler_type: None,
            handler_name: None,
            handler_span: None,
            from_needs: true,
        }
    }
}

struct CallableTarget {
    params: Vec<Type>,
    ret: Type,
    effects: Vec<String>,
    is_unsafe: bool,
    is_extern: bool,
}

impl CallableTarget {
    fn from_type(ty: Type) -> Result<Self, Type> {
        match ty {
            Type::FnPtr {
                params,
                ret,
                effects,
                is_unsafe,
                is_extern,
            } => Ok(Self {
                params,
                ret: *ret,
                effects,
                is_unsafe,
                is_extern,
            }),
            Type::Closure {
                params,
                ret,
                effects,
                ..
            } => Ok(Self {
                params,
                ret: *ret,
                effects,
                is_unsafe: false,
                is_extern: false,
            }),
            other => Err(other),
        }
    }
}

struct FnChecker<'a> {
    structs: &'a HashMap<String, StructInfo>,
    functions: &'a HashMap<String, FnSig>,
    statics: &'a HashMap<String, StaticInfo>,
    trait_impls: &'a HashMap<(String, MarkerTrait), TraitImplInfo>,
    env: Option<&'a TypeEnv>,
    type_params: Vec<String>,
    type_param_bounds: HashMap<String, std::collections::HashSet<MarkerTrait>>,
    self_type: Option<Type>,
    assoc_types: HashMap<String, Type>,
    current_fails: Vec<Type>,
    active_effects: HashMap<String, ActiveEffectBinding>,
    inferred_needs_effect_args: HashMap<String, HashMap<String, Type>>,
    closure_effect_collector: Option<Vec<String>>,
    in_try_depth: usize,
    try_error_collectors: Vec<Vec<Type>>,
    in_try_op_operand: bool,
    try_catch_err_types: HashMap<(ModuleId, LocalExprId), Type>,
    synthesized_enums: HashMap<String, EnumInfo>,
    expected_return: Type,
    in_async_fn: bool,
    return_type_span: Option<Span>,
    scopes: Vec<HashMap<String, Type>>,
    expr_types: HashMap<(ModuleId, LocalExprId), Type>,
    pattern_binding_types: HashMap<(Span, String), Type>,
    method_resolutions: HashMap<(ModuleId, LocalExprId), (String, Option<bool>)>,
    method_receiver_modes: HashMap<(ModuleId, LocalExprId), ReceiverMode>,
    warnings: Vec<Diagnostic>,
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
        functions: &'a HashMap<String, FnSig>,
        statics: &'a HashMap<String, StaticInfo>,
        trait_impls: &'a HashMap<(String, MarkerTrait), TraitImplInfo>,
        fn_name: &str,
        is_unsafe: bool,
    ) -> Self {
        Self::new_with_env(structs, functions, statics, trait_impls, None, fn_name, is_unsafe)
    }

    fn new_with_env(
        structs: &'a HashMap<String, StructInfo>,
        functions: &'a HashMap<String, FnSig>,
        statics: &'a HashMap<String, StaticInfo>,
        trait_impls: &'a HashMap<(String, MarkerTrait), TraitImplInfo>,
        env: Option<&'a TypeEnv>,
        fn_name: &str,
        is_unsafe: bool,
    ) -> Self {
        let (raw_return, in_async_fn) = functions
            .get(fn_name)
            .map(|s| (s.return_type.clone(), s.is_async))
            .unwrap_or((Type::Unit, false));
        let expected_return = match &raw_return {
            Type::Enum(en) => env
                .and_then(|e| e.fails_result_enums.get(en))
                .map(|(ok_ty, _)| ok_ty.clone())
                .unwrap_or(raw_return),
            other => other.clone(),
        };
        let type_params = env
            .and_then(|e| e.fn_generics.get(fn_name).cloned())
            .unwrap_or_default();
        let type_param_bounds = env
            .and_then(|e| e.fn_marker_bounds.get(fn_name).cloned())
            .unwrap_or_default();
        let current_fails = env
            .and_then(|e| e.fn_fails.get(fn_name).cloned())
            .unwrap_or_default();
        let active_effects = env
            .and_then(|e| e.fn_needs.get(fn_name))
            .map(|ns| {
                ns.iter()
                    .map(|eff| (eff.clone(), ActiveEffectBinding::from_needs()))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            structs,
            functions,
            statics,
            trait_impls,
            env,
            type_params,
            type_param_bounds,
            self_type: None,
            assoc_types: HashMap::new(),
            current_fails,
            active_effects,
            inferred_needs_effect_args: HashMap::new(),
            closure_effect_collector: None,
            in_try_depth: 0,
            try_error_collectors: Vec::new(),
            in_try_op_operand: false,
            try_catch_err_types: HashMap::new(),
            synthesized_enums: HashMap::new(),
            expected_return,
            in_async_fn,
            return_type_span: None,
            scopes: vec![HashMap::new()],
            expr_types: HashMap::new(),
            pattern_binding_types: HashMap::new(),
            method_resolutions: HashMap::new(),
            method_receiver_modes: HashMap::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            loop_depth: 0,
            unsafe_depth: if is_unsafe { 1 } else { 0 },
            scope_depth: 0,
            check_concurrency_bounds: true,
            async_frame_locals: None,
        }
    }

    fn reset_for_fn(&mut self, fn_name: &str, is_unsafe: bool) {
        let (raw_return, in_async_fn) = self
            .functions
            .get(fn_name)
            .map(|s| (s.return_type.clone(), s.is_async))
            .unwrap_or((Type::Unit, false));
        self.expected_return = match &raw_return {
            Type::Enum(en) => self
                .env
                .and_then(|e| e.fails_result_enums.get(en))
                .map(|(ok_ty, _)| ok_ty.clone())
                .unwrap_or(raw_return),
            other => other.clone(),
        };
        self.in_async_fn = in_async_fn;
        self.type_params.clear();
        if let Some(gs) = self.env.and_then(|e| e.fn_generics.get(fn_name)) {
            self.type_params.extend(gs.iter().cloned());
        }
        self.type_param_bounds.clear();
        if let Some(bs) = self.env.and_then(|e| e.fn_marker_bounds.get(fn_name)) {
            for (k, v) in bs {
                self.type_param_bounds.insert(k.clone(), v.clone());
            }
        }
        self.self_type = None;
        self.assoc_types.clear();
        self.current_fails.clear();
        if let Some(fs) = self.env.and_then(|e| e.fn_fails.get(fn_name)) {
            self.current_fails.extend(fs.iter().cloned());
        }
        self.active_effects.clear();
        if let Some(ns) = self.env.and_then(|e| e.fn_needs.get(fn_name)) {
            for eff in ns {
                self.active_effects
                    .insert(eff.clone(), ActiveEffectBinding::from_needs());
            }
        }
        self.inferred_needs_effect_args.clear();
        self.closure_effect_collector = None;
        self.in_try_depth = 0;
        self.try_error_collectors.clear();
        self.in_try_op_operand = false;
        self.return_type_span = None;
        self.scopes.truncate(1);
        if self.scopes.is_empty() {
            self.scopes.push(HashMap::new());
        } else {
            self.scopes[0].clear();
        }
        self.loop_depth = 0;
        self.unsafe_depth = if is_unsafe { 1 } else { 0 };
        self.scope_depth = 0;
        self.check_concurrency_bounds = true;
        self.async_frame_locals = None;
    }

    fn require_effect(&mut self, eff: &str, msg: String, span: Span) {
        if self.active_effects.contains_key(eff) {
            return;
        }
        if let Some(ref mut collected) = self.closure_effect_collector {
            collected.push(eff.to_string());
            return;
        }
        self.errors.push(Diagnostic::error("E0500", msg, span));
    }

    fn lookup_enum(&self, name: &str) -> Option<&EnumInfo> {
        self.synthesized_enums
            .get(name)
            .or_else(|| self.env.and_then(|e| e.enums.get(name)))
    }

    fn check_call_fails(
        &mut self,
        callee_desc: &str,
        fail_tys: &[Type],
        is_try_operand: bool,
        span: Span,
    ) {
        if fail_tys.is_empty() || is_try_operand {
            return;
        }
        let err_list = fail_tys
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
        self.errors.push(
            Diagnostic::error(
                "E0245",
                format!(
                    "call to fallible {} declares `fails {}`, which must be handled with `?` or inside a `try`/`catch` block",
                    callee_desc, err_list
                ),
                span,
            )
            .with_primary_label(format!("unhandled `fails {}` error(s)", err_list)),
        );
    }

    fn check_spawn_scoped_effects(
        &mut self,
        fn_name: &str,
        worker_needs: &[String],
        arg_span: Span,
    ) {
        let mut initial_effects: Vec<String> = worker_needs.to_vec();
        initial_effects.sort();
        initial_effects.dedup();

        let mut visited: HashSet<String> = HashSet::new();
        let mut worklist: VecDeque<(String, Vec<String>)> = VecDeque::new();
        for eff in initial_effects {
            if visited.insert(eff.clone()) {
                worklist.push_back((eff.clone(), vec![eff]));
            }
        }

        while let Some((eff, path)) = worklist.pop_front() {
            let is_transitive = path.len() > 1;
            let chain_str = path.join(" -> ");
            let had_effect = self.active_effects.contains_key(&eff);
            let missing_msg = if is_transitive {
                format!(
                    "worker function `{}` in `spawn_scoped` transitively requires effect `{}` (via `{}`) which is not provided or declared in `needs`",
                    fn_name, eff, chain_str
                )
            } else {
                format!(
                    "worker function `{}` in `spawn_scoped` requires effect `{}` which is not provided or declared in `needs`",
                    fn_name, eff
                )
            };
            self.require_effect(&eff, missing_msg, arg_span);

            if !had_effect {
                continue;
            }
            let Some(binding) = self.active_effects.get(&eff).cloned() else {
                continue;
            };

            if self.check_concurrency_bounds {
                if let (false, Some(handler_ty), Some(handler_span)) = (
                    binding.from_needs,
                    binding.handler_type.as_ref(),
                    binding.handler_span,
                ) {
                    if !handler_ty.is_error() {
                        let empty_enums = HashMap::new();
                        let empty_sg = HashMap::new();
                        let cctx = ConcurrencyCtx {
                            structs: self.structs,
                            enums: self.env.map(|e| &e.enums).unwrap_or(&empty_enums),
                            trait_impls: self.trait_impls,
                            struct_generics: self
                                .env
                                .map(|e| &e.struct_generics)
                                .unwrap_or(&empty_sg),
                            type_param_bounds: &self.type_param_bounds,
                        };
                        if let Err(mut violation) = check_type_sync(handler_ty, &cctx) {
                            if violation.field_span.is_none() {
                                violation.field_span = Some(handler_span);
                            }
                            let mut diag = build_trait_violation_diagnostic(
                                "spawn_scoped",
                                handler_ty,
                                &violation,
                                arg_span,
                            );
                            if is_transitive {
                                diag = diag.with_note(
                                    format!(
                                        "effect `{}` is transitively required via `{}`",
                                        eff, chain_str
                                    ),
                                    None,
                                );
                            }
                            self.errors.push(diag);
                        }
                        if let Some(ref hname) = binding.handler_name {
                            if let Some(impl_info) = self
                                .env
                                .and_then(|e| e.effect_impls.get(&(hname.clone(), eff.clone())))
                            {
                                let mut mut_ops: Vec<&str> = impl_info
                                    .methods
                                    .iter()
                                    .filter(|(_, m)| m.self_mutable)
                                    .map(|(op, _)| op.as_str())
                                    .collect();
                                mut_ops.sort_unstable();
                                if let Some(op_name) = mut_ops.first() {
                                    let mut diag = Diagnostic::error(
                                        "E0606",
                                        format!(
                                            "cannot share effect `{}` handler `{}` across `spawn_scoped` tasks: operation `{}` requires `&mut self`",
                                            eff, hname, op_name
                                        ),
                                        arg_span,
                                    )
                                    .with_secondary_span(
                                        handler_span,
                                        format!(
                                            "effect `{}` is provided by `{}` here",
                                            eff, hname
                                        ),
                                    )
                                    .with_note(
                                        "use `&self` with interior synchronization (`Mutex`, `RwLock`, or `AtomicI64`) for effect handlers shared across `spawn_scoped` tasks",
                                        None,
                                    );
                                    if is_transitive {
                                        diag = diag.with_note(
                                            format!(
                                                "effect `{}` is transitively required via `{}`",
                                                eff, chain_str
                                            ),
                                            None,
                                        );
                                    }
                                    self.errors.push(diag);
                                }
                            }
                        }
                    }
                } else {
                    let mut diag = Diagnostic::error(
                        "E0602",
                        format!(
                            "cannot share abstract effect `{}` across `spawn_scoped` tasks: concrete handler cannot be proven `Sync` and read-only (`&self`)",
                            eff
                        ),
                        arg_span,
                    )
                    .with_note(
                        "provide a concrete `Sync` read-only handler via `provide` before entering `scope`",
                        None,
                    );
                    if is_transitive {
                        diag = diag.with_note(
                            format!(
                                "effect `{}` is transitively required via `{}`",
                                eff, chain_str
                            ),
                            None,
                        );
                    }
                    self.errors.push(diag);
                }
            }

            if let (Some(hname), Some(env)) = (binding.handler_name.as_ref(), self.env) {
                if let Some(impl_info) = env.effect_impls.get(&(hname.clone(), eff.clone())) {
                    let mut op_names: Vec<&String> = impl_info.methods.keys().collect();
                    op_names.sort();
                    let mut next_effects: Vec<String> = Vec::new();
                    for op_name in op_names {
                        let method_info = &impl_info.methods[op_name];
                        if let Some(ns) = env.fn_needs.get(&method_info.mangled_name) {
                            for n in ns {
                                next_effects.push(n.clone());
                            }
                        }
                        if let Some(ns) = env
                            .impl_method_needs
                            .get(&(hname.clone(), op_name.clone()))
                        {
                            for n in ns {
                                next_effects.push(n.clone());
                            }
                        }
                    }
                    next_effects.sort();
                    next_effects.dedup();
                    for next_eff in next_effects {
                        if visited.insert(next_eff.clone()) {
                            let mut next_path = path.clone();
                            next_path.push(next_eff.clone());
                            worklist.push_back((next_eff, next_path));
                        }
                    }
                }
            }
        }
    }

    fn check_callable_call(
        &mut self,
        target: CallableTarget,
        callee_name: Option<&str>,
        args: &[Expr],
        is_try_operand: bool,
        span: Span,
    ) -> Type {
        if target.is_extern && self.unsafe_depth == 0 {
            let msg = match callee_name {
                Some(name) => format!(
                    // SAFETY-REVIEW: diagnostic string enforcing E0403 unsafe boundary.
                    "call to extern FFI function pointer `{}` requires an `unsafe` block or `unsafe fn`",
                    name
                ),
                // SAFETY-REVIEW: diagnostic string enforcing E0403 unsafe boundary.
                None => "call through extern FFI function pointer requires an `unsafe` block or `unsafe fn`".to_string(),
            };
            self.errors.push(
                Diagnostic::error("E0403", msg, span).with_note(
                    "foreign functions cannot be verified by the Ichor compiler",
                    None,
                ),
            );
        } else if target.is_unsafe && self.unsafe_depth == 0 {
            let msg = match callee_name {
                Some(name) => format!(
                    // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                    "call to unsafe function pointer `{}` requires an `unsafe` block or `unsafe fn`",
                    name
                ),
                // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                None => "call through unsafe function pointer requires an `unsafe` block or `unsafe fn`".to_string(),
            };
            self.errors.push(
                Diagnostic::error("E0402", msg, span).with_note(
                    "caller must uphold the function's safety invariants inside `unsafe`",
                    None,
                ),
            );
        }
        if args.len() != target.params.len() {
            let msg = match callee_name {
                Some(name) => format!(
                    "function `{}` expects {} arguments, found {}",
                    name,
                    target.params.len(),
                    args.len()
                ),
                None => format!(
                    "function pointer expects {} argument(s), found {}",
                    target.params.len(),
                    args.len()
                ),
            };
            self.errors.push(Diagnostic::error("E0225", msg, span));
        }
        for (arg, pty) in args.iter().zip(target.params.iter()) {
            let actual = self.check_expr(arg, Some(pty));
            if !types_compatible(&actual, pty) {
                let msg = match callee_name {
                    Some(name) => format!(
                        "argument type mismatch in call to `{}`: expected `{}`, found `{}`",
                        name, pty, actual
                    ),
                    None => format!(
                        "argument type mismatch: expected `{}`, found `{}`",
                        pty, actual
                    ),
                };
                self.errors.push(Diagnostic::error("E0226", msg, arg.span));
            }
        }
        for arg in args.iter().skip(target.params.len()) {
            self.check_expr(arg, None);
        }
        for eff in &target.effects {
            let msg = match callee_name {
                Some(name) => format!(
                    "call to `{}` requires effect `{}` which is not provided or declared in `needs`",
                    name, eff
                ),
                None => format!(
                    "call through function pointer requires effect `{}` which is not provided or declared in `needs`",
                    eff
                ),
            };
            self.require_effect(eff, msg, span);
        }
        if let Type::Enum(ref ename) = target.ret {
            if let Some((_, fail_tys)) = self
                .env
                .and_then(|e| e.fails_result_enums.get(ename))
                .cloned()
            {
                let callee_desc = match callee_name {
                    Some(name) => format!("function `{}`", name),
                    None => "function value".to_string(),
                };
                self.check_call_fails(&callee_desc, &fail_tys, is_try_operand, span);
            }
        }
        target.ret
    }

    fn build_catch_error_type(&mut self, collected: &[Type], span: Span) -> Type {
        let canonical = canonicalize_fail_types(collected);
        match canonical.len() {
            0 => Type::Unit,
            1 => canonical.into_iter().next().unwrap(),
            _ => {
                let suffix = canonical
                    .iter()
                    .map(mangle_resolved_type)
                    .collect::<Vec<_>>()
                    .join("__");
                let union_name = format!("__FailsUnion_{}", suffix);
                let exists_in_env = self
                    .env
                    .is_some_and(|e| e.enums.contains_key(&union_name));
                if !exists_in_env && !self.synthesized_enums.contains_key(&union_name) {
                    let variants = canonical
                        .iter()
                        .enumerate()
                        .map(|(i, ety)| {
                            let fields = if *ety == Type::Unit {
                                Vec::new()
                            } else {
                                vec![("_0".to_string(), ety.clone())]
                            };
                            let tuple_fields = if *ety == Type::Unit {
                                Vec::new()
                            } else {
                                vec![ety.clone()]
                            };
                            EnumVariantInfo {
                                name: mangle_resolved_type(ety),
                                tag: i as i64,
                                is_tuple: !tuple_fields.is_empty(),
                                is_struct: false,
                                fields,
                                tuple_fields,
                                struct_fields: Vec::new(),
                            }
                        })
                        .collect();
                    self.synthesized_enums.insert(
                        union_name.clone(),
                        EnumInfo {
                            name: union_name.clone(),
                            generics: Vec::new(),
                            variants,
                            span,
                        },
                    );
                }
                Type::Enum(union_name)
            }
        }
    }

    fn record_propagated_errors(&mut self, err_tys: &[Type], span: Span) {
        if self.in_try_depth > 0 {
            if let Some(collector) = self.try_error_collectors.last_mut() {
                for ety in err_tys {
                    collector.push(ety.clone());
                }
            }
            return;
        }
        if !self.current_fails.is_empty() {
            let declared = self
                .current_fails
                .iter()
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
                .join(" | ");
            for ety in err_tys {
                if ety.is_error() {
                    continue;
                }
                let allowed = self
                    .current_fails
                    .iter()
                    .any(|cf| types_compatible(ety, cf));
                if !allowed {
                    self.errors.push(
                        Diagnostic::error(
                            "E0245",
                            format!(
                                "`?` cannot propagate error type `{}`: enclosing function declares `fails {}`",
                                ety, declared
                            ),
                            span,
                        )
                        .with_primary_label(format!(
                            "`{}` is not in `fails {}`",
                            ety, declared
                        )),
                    );
                }
            }
            return;
        }
        let err_list = err_tys
            .iter()
            .map(|t| t.to_string())
            .collect::<Vec<_>>()
            .join(" | ");
        self.errors.push(Diagnostic::error(
            "E0245",
            format!(
                "`?` cannot propagate error type `{}` in a function without a `fails` clause or enclosing `try` block",
                err_list
            ),
            span,
        ));
    }

    fn check_try_op(&mut self, inner: &Expr, span: Span) -> Type {
        self.in_try_op_operand = true;
        let inner_ty = self.check_expr(inner, None);
        if inner_ty.is_error() {
            return Type::Error;
        }
        // 1. Synthesized `fails` tagged Result union
        if let Type::Enum(ref ename) = inner_ty {
            if let Some((ok_ty, fail_tys)) = self
                .env
                .and_then(|e| e.fails_result_enums.get(ename))
                .cloned()
            {
                self.record_propagated_errors(&fail_tys, span);
                return ok_ty;
            }
        }
        // 2. User-defined or monomorphized Result / Option enum
        if let Type::Enum(ref ename) = inner_ty {
            if let Some(ei) = self.lookup_enum(ename).cloned() {
                let is_opt = ei.variants.iter().any(|v| v.name == "Some")
                    && ei.variants.iter().any(|v| v.name == "None");
                let is_res = ei.variants.iter().any(|v| v.name == "Ok")
                    && ei.variants.iter().any(|v| v.name == "Err");
                if is_res {
                    let ok_ty = ei
                        .variants
                        .iter()
                        .find(|v| v.name == "Ok")
                        .and_then(|v| v.tuple_fields.first().cloned())
                        .unwrap_or(Type::Unit);
                    let err_ty = ei
                        .variants
                        .iter()
                        .find(|v| v.name == "Err")
                        .and_then(|v| v.tuple_fields.first().cloned())
                        .unwrap_or(Type::Unit);
                    if self.in_try_depth > 0 || !self.current_fails.is_empty() {
                        self.record_propagated_errors(&[err_ty], span);
                    } else {
                        let ret_err_ty = match &self.expected_return {
                            Type::Enum(ren) => self.lookup_enum(ren).and_then(|rei| {
                                rei.variants.iter().find(|v| v.name == "Err").map(|v| {
                                    v.tuple_fields.first().cloned().unwrap_or(Type::Unit)
                                })
                            }),
                            Type::Generic {
                                name: rname,
                                args: rargs,
                            } if rname == "Result" => {
                                Some(rargs.get(1).cloned().unwrap_or(Type::Unit))
                            }
                            _ => None,
                        };
                        match ret_err_ty {
                            Some(rety) => {
                                if !types_compatible(&err_ty, &rety) {
                                    self.errors.push(Diagnostic::error(
                                        "E0245",
                                        format!(
                                            "`?` error type mismatch: cannot propagate `{}` into `{}` (expected error type `{}`)",
                                            err_ty, self.expected_return, rety
                                        ),
                                        span,
                                    ));
                                }
                            }
                            None => {
                                self.errors.push(Diagnostic::error(
                                    "E0245",
                                    format!(
                                        "`?` on `{}` requires a compatible return type, found `{}`",
                                        inner_ty, self.expected_return
                                    ),
                                    span,
                                ));
                            }
                        }
                    }
                    return ok_ty;
                } else if is_opt {
                    let ok_ty = ei
                        .variants
                        .iter()
                        .find(|v| v.name == "Some")
                        .and_then(|v| v.tuple_fields.first().cloned())
                        .unwrap_or(Type::Unit);
                    if self.in_try_depth > 0 {
                        if let Some(collector) = self.try_error_collectors.last_mut() {
                            collector.push(Type::Unit);
                        }
                    } else {
                        let ret_compatible = match &self.expected_return {
                            Type::Enum(ren) => self
                                .lookup_enum(ren)
                                .is_some_and(|rei| rei.variants.iter().any(|v| v.name == "None")),
                            Type::Generic { name: rname, .. } => rname == "Option",
                            _ => false,
                        };
                        if !ret_compatible {
                            self.errors.push(Diagnostic::error(
                                "E0245",
                                format!(
                                    "`?` on `{}` requires a compatible return type, found `{}`",
                                    inner_ty, self.expected_return
                                ),
                                span,
                            ));
                        }
                    }
                    return ok_ty;
                }
            }
        } else if let Type::Generic { ref name, ref args } = inner_ty {
            if name == "Result" {
                let ok_ty = args.first().cloned().unwrap_or(Type::Unit);
                let err_ty = args.get(1).cloned().unwrap_or(Type::Unit);
                if self.in_try_depth > 0 || !self.current_fails.is_empty() {
                    self.record_propagated_errors(&[err_ty], span);
                } else {
                    let ret_err_ty = match &self.expected_return {
                        Type::Generic {
                            name: rname,
                            args: rargs,
                        } if rname == "Result" => {
                            Some(rargs.get(1).cloned().unwrap_or(Type::Unit))
                        }
                        Type::Enum(ren) => self.lookup_enum(ren).and_then(|rei| {
                            rei.variants.iter().find(|v| v.name == "Err").map(|v| {
                                v.tuple_fields.first().cloned().unwrap_or(Type::Unit)
                            })
                        }),
                        _ => None,
                    };
                    match ret_err_ty {
                        Some(rety) => {
                            if !types_compatible(&err_ty, &rety) {
                                self.errors.push(Diagnostic::error(
                                    "E0245",
                                    format!(
                                        "`?` error type mismatch: cannot propagate `{}` into `{}` (expected error type `{}`)",
                                        err_ty, self.expected_return, rety
                                    ),
                                    span,
                                ));
                            }
                        }
                        None => {
                            self.errors.push(Diagnostic::error(
                                "E0245",
                                format!(
                                    "`?` on `{}` requires a compatible return type, found `{}`",
                                    inner_ty, self.expected_return
                                ),
                                span,
                            ));
                        }
                    }
                }
                return ok_ty;
            } else if name == "Option" {
                let ok_ty = args.first().cloned().unwrap_or(Type::Unit);
                if self.in_try_depth > 0 {
                    if let Some(collector) = self.try_error_collectors.last_mut() {
                        collector.push(Type::Unit);
                    }
                } else {
                    let ret_compatible = match &self.expected_return {
                        Type::Generic { name: rname, .. } => rname == "Option",
                        Type::Enum(ren) => self
                            .lookup_enum(ren)
                            .is_some_and(|rei| rei.variants.iter().any(|v| v.name == "None")),
                        _ => false,
                    };
                    if !ret_compatible {
                        self.errors.push(Diagnostic::error(
                            "E0245",
                            format!(
                                "`?` on `{}` requires a compatible return type, found `{}`",
                                inner_ty, self.expected_return
                            ),
                            span,
                        ));
                    }
                }
                return ok_ty;
            }
        }
        self.errors.push(Diagnostic::error(
            "E0245",
            format!(
                "`?` operator cannot be applied to non-fallible type `{}`",
                inner_ty
            ),
            span,
        ));
        inner_ty
    }

    fn resolve_ty(&self, ty: &TypeExpr) -> Result<Type, Diagnostic> {
        resolve_type_opt_env(
            ty,
            self.structs,
            self.env,
            &self.type_params,
            self.self_type.as_ref(),
            if self.assoc_types.is_empty() {
                None
            } else {
                Some(&self.assoc_types)
            },
        )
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
        self.check_fn_body(f);
    }

    fn check_method(&mut self, f: &FnDef, sig: &FnSig) {
        self.return_type_span = f.return_type.as_ref().map(|t| t.span);
        for (name, _, ty) in &sig.params {
            self.insert(name.clone(), ty.clone());
        }
        self.check_fn_body(f);
    }

    fn check_fn_body(&mut self, f: &FnDef) {
        let body_ty = self.check_block(&f.body, Some(&self.expected_return.clone()));
        if self.expected_return != Type::Unit && !self.expected_return.is_error() {
            if let Some(tail) = &f.body.tail_expr {
                if !types_compatible(&body_ty, &self.expected_return) {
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
        let mut diverges = false;
        for stmt in &block.stmts {
            self.check_stmt(stmt);
            match &stmt.kind {
                StmtKind::Return(_) | StmtKind::Break | StmtKind::Continue | StmtKind::BreakVal(_) => {
                    diverges = true;
                }
                StmtKind::Expr(e) if self.expr_types.get(&e.key()) == Some(&Type::Never) => {
                    diverges = true;
                }
                _ => {}
            }
        }
        let ty = if let Some(tail) = &block.tail_expr {
            self.check_expr(tail, expected_tail)
        } else if diverges {
            Type::Never
        } else {
            Type::Unit
        };
        self.scopes.pop();
        ty
    }

    fn bind_pattern(&mut self, pat: &Pattern, ty: &Type) {
        let mut bindings: HashMap<String, (Type, Span)> = HashMap::new();
        self.collect_pattern_bindings(pat, ty, &mut bindings);
        for (name, (bty, _)) in bindings {
            self.insert(name, bty);
        }
    }

    fn collect_pattern_bindings(
        &mut self,
        pat: &Pattern,
        ty: &Type,
        out: &mut HashMap<String, (Type, Span)>,
    ) {
        let peeled = match ty {
            Type::Ref { inner, .. } => inner.as_ref(),
            other => other,
        };
        match &pat.kind {
            PatternKind::Wildcard => {}
            PatternKind::Binding { name, .. } => {
                // Don't bind unit enum variants or None as local variables
                let is_unit_variant = match peeled {
                    Type::Enum(en_name) => self
                        .env
                        .and_then(|e| e.enums.get(en_name))
                        .is_some_and(|en| {
                            en.variants
                                .iter()
                                .any(|v| !v.is_tuple && !v.is_struct && v.name == *name)
                        }),
                    Type::Generic { name: gname, .. } if gname == "Option" => name == "None",
                    Type::Error => {
                        name == "None"
                            || self.env.is_some_and(|e| {
                                e.enums.values().any(|en| {
                                    en.variants
                                        .iter()
                                        .any(|v| !v.is_tuple && !v.is_struct && v.name == *name)
                                })
                            })
                    }
                    _ => false,
                };
                if !is_unit_variant {
                    self.pattern_binding_types
                        .insert((pat.span, name.clone()), ty.clone());
                    out.insert(name.clone(), (ty.clone(), pat.span));
                }
            }
            PatternKind::Tuple(pats) => {
                let elem_tys: Vec<Type> = match peeled {
                    Type::Tuple(ts) => ts.clone(),
                    _ => vec![Type::Error; pats.len()],
                };
                for (i, p) in pats.iter().enumerate() {
                    let pt = elem_tys.get(i).cloned().unwrap_or(Type::Error);
                    self.collect_pattern_bindings(p, &pt, out);
                }
            }
            PatternKind::Slice(pats) => {
                let elem = self.iter_elem_type(ty);
                for p in pats {
                    self.collect_pattern_bindings(p, &elem, out);
                }
            }
            PatternKind::TupleVariant {
                path: segments,
                fields: args,
            } => {
                let variant_name = segments.last().map(|s| s.as_str()).unwrap_or("");
                let mut field_tys: Vec<Type> = Vec::new();
                if let Type::Generic { name, args: gargs } = peeled {
                    if ((name == "Option" && variant_name == "Some")
                        || (name == "Result" && variant_name == "Ok"))
                        && !gargs.is_empty()
                    {
                        field_tys.push(gargs[0].clone());
                    } else if name == "Result" && variant_name == "Err" && gargs.len() >= 2 {
                        field_tys.push(gargs[1].clone());
                    }
                }
                if field_tys.is_empty() {
                    if let Some(env) = self.env {
                        let ty_enum = match peeled {
                            Type::Enum(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
                            _ => None,
                        };
                        let path_enum = if segments.len() >= 2 {
                            Some(segments[segments.len() - 2].as_str())
                        } else {
                            None
                        };
                        let en_info = ty_enum
                            .and_then(|n| env.enums.get(n))
                            .or_else(|| path_enum.and_then(|n| env.enums.get(n)));
                        if let Some(en) = en_info {
                            if let Some(v) = en.variants.iter().find(|v| v.name == variant_name) {
                                field_tys = v.tuple_fields.clone();
                            }
                        } else if let Some(st) = self.structs.get(variant_name) {
                            field_tys = st.fields.iter().map(|(_, t)| t.clone()).collect();
                        }
                    } else if let Some(st) = self.structs.get(variant_name) {
                        field_tys = st.fields.iter().map(|(_, t)| t.clone()).collect();
                    }
                }
                for (i, p) in args.iter().enumerate() {
                    let pt = field_tys.get(i).cloned().unwrap_or(Type::Error);
                    self.collect_pattern_bindings(p, &pt, out);
                }
            }
            PatternKind::StructVariant {
                path: segments,
                fields,
                ..
            } => {
                let target = segments.last().map(|s| s.as_str()).unwrap_or("");
                let mut field_map: HashMap<String, Type> = HashMap::new();
                if let Some(st) = self.structs.get(target) {
                    for (fname, fty) in &st.fields {
                        field_map.insert(fname.clone(), fty.clone());
                    }
                } else if let Some(env) = self.env {
                    let ty_enum = match peeled {
                        Type::Enum(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
                        _ => None,
                    };
                    let path_enum = if segments.len() >= 2 {
                        Some(segments[segments.len() - 2].as_str())
                    } else {
                        None
                    };
                    if let Some(en) = ty_enum
                        .and_then(|n| env.enums.get(n))
                        .or_else(|| path_enum.and_then(|n| env.enums.get(n)))
                    {
                        if let Some(v) = en.variants.iter().find(|v| v.name == target) {
                            for (fname, fty) in &v.struct_fields {
                                field_map.insert(fname.clone(), fty.clone());
                            }
                        }
                    }
                }
                for (fname, opt_subpat) in fields {
                    let fty = field_map.get(fname).cloned().unwrap_or(Type::Error);
                    if let Some(sub) = opt_subpat {
                        self.collect_pattern_bindings(sub, &fty, out);
                    } else {
                        self.pattern_binding_types
                            .insert((pat.span, fname.clone()), fty.clone());
                        out.insert(fname.clone(), (fty, pat.span));
                    }
                }
            }
            PatternKind::Or(alts) => {
                type AltBindings = (Span, HashMap<String, (Type, Span)>);
                let mut alt_bindings: Vec<AltBindings> = Vec::new();
                for alt in alts {
                    let mut b = HashMap::new();
                    self.collect_pattern_bindings(alt, ty, &mut b);
                    alt_bindings.push((alt.span, b));
                }
                if let Some((first_span, first_map)) = alt_bindings.first() {
                    for (alt_span, alt_map) in alt_bindings.iter().skip(1) {
                        for (name, (first_ty, first_bind_span)) in first_map {
                            match alt_map.get(name) {
                                None => {
                                    self.errors.push(
                                        Diagnostic::error(
                                            "E0252",
                                            format!(
                                                "variable `{}` is not bound in all alternatives of `|` pattern",
                                                name
                                            ),
                                            *alt_span,
                                        )
                                        .with_primary_label(format!(
                                            "pattern doesn't bind `{}`",
                                            name
                                        ))
                                        .with_secondary_span(
                                            *first_bind_span,
                                            format!("`{}` bound here", name),
                                        ),
                                    );
                                }
                                Some((alt_ty, alt_bind_span)) => {
                                    if !types_compatible(alt_ty, first_ty) {
                                        self.errors.push(
                                            Diagnostic::error(
                                                "E0252",
                                                format!(
                                                    "mismatched types for binding `{}` in `|` pattern: expected `{}`, found `{}`",
                                                    name, first_ty, alt_ty
                                                ),
                                                *alt_bind_span,
                                            )
                                            .with_primary_label(format!(
                                                "expected `{}`, found `{}`",
                                                first_ty, alt_ty
                                            ))
                                            .with_secondary_span(
                                                *first_bind_span,
                                                format!("first bound with type `{}` here", first_ty),
                                            ),
                                        );
                                    }
                                }
                            }
                        }
                        for (name, (_, alt_bind_span)) in alt_map {
                            if !first_map.contains_key(name) {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0252",
                                        format!(
                                            "variable `{}` is not bound in all alternatives of `|` pattern",
                                            name
                                        ),
                                        *alt_bind_span,
                                    )
                                    .with_primary_label(format!(
                                        "`{}` is not bound in earlier alternative",
                                        name
                                    ))
                                    .with_secondary_span(
                                        *first_span,
                                        format!("pattern doesn't bind `{}`", name),
                                    ),
                                );
                            }
                        }
                    }
                    for (name, entry) in first_map {
                        out.insert(name.clone(), entry.clone());
                    }
                }
            }
            PatternKind::IntLit(_)
            | PatternKind::FloatLit(_)
            | PatternKind::BoolLit(_)
            | PatternKind::CharLit(_)
            | PatternKind::StringLit(_)
            | PatternKind::Range { .. }
            | PatternKind::Path(_) => {}
        }
    }

    fn iter_elem_type(&self, iter_ty: &Type) -> Type {
        match iter_ty {
            Type::Array { elem, .. } | Type::Slice(elem) => (**elem).clone(),
            Type::Ref { inner, .. } => self.iter_elem_type(inner),
            Type::Generic { name, args } => match name.as_str() {
                "Range" => args.first().cloned().unwrap_or(Type::I64),
                "Iter" => Type::Ref {
                    mutable: false,
                    inner: Box::new(args.first().cloned().unwrap_or(Type::Error)),
                },
                "IterMut" => Type::Ref {
                    mutable: true,
                    inner: Box::new(args.first().cloned().unwrap_or(Type::Error)),
                },
                "IntoIter" | "Vec" | "Set" => args.first().cloned().unwrap_or(Type::Error),
                "Map" => {
                    let k = args.first().cloned().unwrap_or(Type::Error);
                    let v = args.get(1).cloned().unwrap_or(Type::Error);
                    Type::Tuple(vec![k, v])
                }
                _ => args.first().cloned().unwrap_or(Type::Error),
            },
            _ => Type::I64,
        }
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { name, ty, init, .. } => {
                let annotated = ty.as_ref().map(|t| match self.resolve_ty(t) {
                    Ok(rt) => (rt, t.span),
                    Err(e) => {
                        self.errors.push(e);
                        (Type::Error, t.span)
                    }
                });
                let init_ty = self.check_expr(init, annotated.as_ref().map(|(t, _)| t));
                let final_ty = if let Some((ann, ann_span)) = annotated {
                    if !types_compatible(&init_ty, &ann) {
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
            StmtKind::LetPat { pat, ty, init, .. } => {
                let annotated = ty.as_ref().map(|t| match self.resolve_ty(t) {
                    Ok(rt) => (rt, t.span),
                    Err(e) => {
                        self.errors.push(e);
                        (Type::Error, t.span)
                    }
                });
                let init_ty = self.check_expr(init, annotated.as_ref().map(|(t, _)| t));
                let final_ty = if let Some((ann, ann_span)) = annotated {
                    if !types_compatible(&init_ty, &ann) {
                        self.errors.push(
                            Diagnostic::error(
                                "E0205",
                                format!(
                                    "type mismatch in `let`: expected `{}`, found `{}`",
                                    ann, init_ty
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
                self.bind_pattern(pat, &final_ty);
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
                if !types_compatible(&val_ty, &target_ty) {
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
            StmtKind::For { pat, iter, body } => {
                let iter_ty = self.check_expr(iter, None);
                let elem_ty = self.iter_elem_type(&iter_ty);
                self.scopes.push(HashMap::new());
                self.bind_pattern(pat, &elem_ty);
                self.loop_depth += 1;
                self.check_block(body, None);
                self.loop_depth -= 1;
                self.scopes.pop();
            }
            StmtKind::Loop { body } => {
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
                if !types_compatible(&actual, &expected) {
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
            StmtKind::BreakVal(opt_expr) => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::error(
                        "E0209",
                        "`break` outside of a loop",
                        stmt.span,
                    ));
                }
                if let Some(e) = opt_expr {
                    self.check_expr(e, None);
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

    fn check_mut_borrow_place(&mut self, place: &Expr, borrow_span: Span) {
        match &place.kind {
            ExprKind::Deref(inner) => {
                if let Some(inner_ty) = self.expr_types.get(&inner.key()).cloned() {
                    match inner_ty {
                        Type::Ref { mutable: false, .. } => {
                            self.errors.push(Diagnostic::error(
                                "E0304",
                                "cannot borrow as mutable through immutable reference `view T` (`&T`)",
                                borrow_span,
                            ));
                        }
                        Type::RawPtr { mutable: false, .. } => {
                            self.errors.push(Diagnostic::error(
                                "E0304",
                                "cannot borrow as mutable through immutable raw pointer `*const T`",
                                borrow_span,
                            ));
                        }
                        Type::Ref { mutable: true, .. } => {
                            if !matches!(inner.kind, ExprKind::Ident(_)) {
                                self.check_mut_borrow_place(inner, borrow_span);
                            }
                        }
                        Type::Box(_) => {
                            self.check_mut_borrow_place(inner, borrow_span);
                        }
                        _ => {}
                    }
                }
            }
            ExprKind::FieldAccess { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => {
                if let Some(base_ty) = self.expr_types.get(&base.key()).cloned() {
                    match base_ty {
                        Type::Ref { mutable: false, .. } => {
                            self.errors.push(Diagnostic::error(
                                "E0304",
                                "cannot borrow as mutable through immutable reference `view T` (`&T`)",
                                borrow_span,
                            ));
                        }
                        Type::RawPtr { mutable: false, .. } => {
                            self.errors.push(Diagnostic::error(
                                "E0304",
                                "cannot borrow as mutable through immutable raw pointer `*const T`",
                                borrow_span,
                            ));
                        }
                        Type::Ref { mutable: true, .. } => {
                            if !matches!(base.kind, ExprKind::Ident(_)) {
                                self.check_mut_borrow_place(base, borrow_span);
                            }
                        }
                        _ => {
                            self.check_mut_borrow_place(base, borrow_span);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn check_static_access(&mut self, name: &str, span: Span) -> Option<Type> {
        let st = self.statics.get(name)?;
        if st.mutable && self.unsafe_depth == 0 {
            self.errors.push(
                Diagnostic::error(
                    "E0404",
                    format!(
                        // SAFETY-REVIEW: diagnostic string literal enforcing E0404 unsafe boundary.
                        "use of mutable static `{}` requires an `unsafe` block or `unsafe fn`",
                        name
                    ),
                    span,
                )
                .with_note(
                    "mutable global state can cause data races and aliasing violations",
                    Some(st.span),
                ),
            );
        }
        Some(st.ty.clone())
    }

    fn check_unsafe_builtin(&mut self, callee: &str, span: Span) {
        if let Some(note) = unsafe_builtin_note(callee) {
            if self.unsafe_depth == 0 {
                self.errors.push(
                    Diagnostic::error(
                        "E0402",
                        format!(
                            // SAFETY-REVIEW: diagnostic string literal enforcing E0402 unsafe boundary.
                            "call to unsafe intrinsic `{}` requires an `unsafe` block or `unsafe fn`",
                            callee
                        ),
                        span,
                    )
                    .with_note(note, None),
                );
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr, expected: Option<&Type>) -> Type {
        let is_try_operand = std::mem::replace(&mut self.in_try_op_operand, false);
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
            ExprKind::CharLit(_) => Type::Char,
            ExprKind::StringLit(_) => match expected {
                Some(Type::RawPtr {
                    mutable: false,
                    inner,
                }) if matches!(inner.as_ref(), Type::U8) => Type::RawPtr {
                    mutable: false,
                    inner: Box::new(Type::U8),
                },
                _ => Type::Str,
            },
            ExprKind::StringInterp { exprs, .. } => {
                for e in exprs {
                    self.check_expr(e, None);
                }
                Type::Str
            }
            ExprKind::UnitLit => Type::Unit,
            ExprKind::Ident(name) => match self.lookup(name) {
                Some(t) => t,
                None => {
                    if let Some(ty) = self.check_static_access(name, expr.span) {
                        ty
                    } else if let Some(sig) = self.functions.get(name) {
                        let effects = self
                            .env
                            .and_then(|e| e.fn_needs.get(name))
                            .cloned()
                            .map(canonicalize_effects)
                            .unwrap_or_default();
                        Type::FnPtr {
                            params: sig.params.iter().map(|(_, _, t)| t.clone()).collect(),
                            ret: Box::new(sig.return_type.clone()),
                            effects,
                            is_unsafe: sig.is_unsafe,
                            is_extern: sig.is_extern,
                        }
                    } else if name == "None" {
                        expected.cloned().unwrap_or_else(|| Type::Generic {
                            name: "Option".to_string(),
                            args: Vec::new(),
                        })
                    } else if let Some(enum_name) = self.env.and_then(|e| {
                        e.enums.values().find_map(|en| {
                            if en.variants.iter().any(|v| v.name == *name) {
                                Some(en.name.clone())
                            } else {
                                None
                            }
                        })
                    }) {
                        Type::Enum(enum_name)
                    } else if self.structs.contains_key(name) {
                        // Unit struct literal expression (e.g., `ConsoleLogger`)
                        Type::Struct(name.clone())
                    } else {
                        let candidates = self
                            .scopes
                            .iter()
                            .flat_map(|s| s.keys().map(|k| k.as_str()))
                            .chain(self.statics.keys().map(|k| k.as_str()));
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
                        } else if inner_ty.is_integer()
                            || matches!(
                                &inner_ty,
                                Type::Simd { elem, .. } if elem.is_integer() || **elem == Type::Bool
                            )
                        {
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
                    UnaryOp::BitNot => {
                        if inner_ty.is_integer()
                            || matches!(&inner_ty, Type::Simd { elem, .. } if elem.is_integer())
                        {
                            inner_ty
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0212",
                                format!("cannot apply `~` to type `{}`", inner_ty),
                                expr.span,
                            ));
                            inner_ty
                        }
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let raw_lhs = self.check_expr(lhs, expected);
                let lhs_ty = match &raw_lhs {
                    Type::Ref { inner, .. } if inner.is_numeric() || **inner == Type::Bool => {
                        (**inner).clone()
                    }
                    _ => raw_lhs,
                };
                let raw_rhs = self.check_expr(rhs, Some(&lhs_ty));
                let rhs_ty = match &raw_rhs {
                    Type::Ref { inner, .. } if inner.is_numeric() || **inner == Type::Bool => {
                        (**inner).clone()
                    }
                    _ => raw_rhs,
                };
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
                if *mutable && !inner_ty.is_error() {
                    self.check_mut_borrow_place(inner, expr.span);
                }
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
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => self.check_call(callee, type_args, args, expected, is_try_operand, expr.span),
            ExprKind::CallExpr { callee, args } => {
                let callee_ty = self.check_expr(callee, None);
                match CallableTarget::from_type(callee_ty) {
                    Ok(target) => {
                        self.check_callable_call(target, None, args, is_try_operand, expr.span)
                    }
                    Err(Type::Error) => {
                        for a in args {
                            self.check_expr(a, None);
                        }
                        Type::Error
                    }
                    Err(other) => {
                        for a in args {
                            self.check_expr(a, None);
                        }
                        self.errors.push(Diagnostic::error(
                            "E0205",
                            format!("cannot call value of non-function type `{}`", other),
                            callee.span,
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::SimdAssociatedCall { ty, method, args } => {
                self.check_simd_associated_call(ty, method, args, expr.span)
            }
            ExprKind::StructLit { name, fields, .. } => {
                // Support struct-style enum variant construction: `Enum::Variant { field: val }`
                if let Some((enum_name, var_name)) = name.split_once("::") {
                    if let Some(en) = self.env.and_then(|e| e.enums.get(enum_name)) {
                        if let Some(vinfo) = en
                            .variants
                            .iter()
                            .find(|v| v.name == var_name && v.is_struct)
                        {
                            if fields.len() != vinfo.fields.len() {
                                self.errors.push(Diagnostic::error(
                                    "E0217",
                                    format!(
                                        "enum variant `{}` expects {} fields, found {}",
                                        name,
                                        vinfo.fields.len(),
                                        fields.len()
                                    ),
                                    expr.span,
                                ));
                            }
                            let mut seen = std::collections::HashSet::new();
                            for (fname, fexpr) in fields {
                                if !seen.insert(fname.clone()) {
                                    self.errors.push(Diagnostic::error(
                                        "E0229",
                                        format!("duplicate field `{}` in variant `{}`", fname, name),
                                        fexpr.span,
                                    ));
                                }
                                if let Some((_, expected_fty)) =
                                    vinfo.fields.iter().find(|(n, _)| n == fname)
                                {
                                    let actual = self.check_expr(fexpr, Some(expected_fty));
                                    if !types_compatible(expected_fty, &actual) {
                                        self.errors.push(Diagnostic::error(
                                            "E0218",
                                            format!(
                                                "field `{}` of variant `{}` expects `{}`, found `{}`",
                                                fname, name, expected_fty, actual
                                            ),
                                            fexpr.span,
                                        ));
                                    }
                                } else {
                                    self.check_expr(fexpr, None);
                                    self.errors.push(Diagnostic::error(
                                        "E0219",
                                        format!("unknown field `{}` on variant `{}`", fname, name),
                                        fexpr.span,
                                    ));
                                }
                            }
                            return Type::Enum(enum_name.to_string());
                        }
                    }
                }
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
                    Type::Struct(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
                    Type::Ref { inner, .. } => match inner.as_ref() {
                        Type::Struct(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
                        _ => None,
                    },
                    Type::Box(inner) => match inner.as_ref() {
                        Type::Struct(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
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
                match self.resolve_ty(ty) {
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
                            format!("__await_{}_{}", inner.module_id.0, inner.id.0),
                            fut_ty.clone(),
                            inner.span,
                        ));
                    }
                }
                match &fut_ty {
                    Type::Struct(s) if s == "__YieldNow" => Type::Unit,
                    Type::Struct(s) if s.starts_with("__AsyncFrame_") => {
                        let target_fn = &s["__AsyncFrame_".len()..];
                        if let Some(needed) =
                            self.env.and_then(|e| e.fn_needs.get(target_fn)).cloned()
                        {
                            for eff in &needed {
                                self.require_effect(
                                    eff,
                                    format!(
                                        "awaiting async future `{}` requires effect `{}` which is not provided or declared in `needs`",
                                        target_fn, eff
                                    ),
                                    expr.span,
                                );
                            }
                        }
                        self.functions
                            .get(target_fn)
                            .map(|sig| sig.return_type.clone())
                            .unwrap_or(Type::Unit)
                    }
                    Type::Struct(s) if self.functions.contains_key(&format!("__poll_{}", s)) => {
                        self.structs
                            .get(s)
                            .and_then(|st| {
                                st.fields
                                    .iter()
                                    .find(|(fname, _)| fname == "__result")
                                    .map(|(_, fty)| fty.clone())
                            })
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
            ExprKind::Move(inner) | ExprKind::MutArg(inner) => self.check_expr(inner, expected),
            ExprKind::Tuple(elems) => {
                let exp_elems = match expected {
                    Some(Type::Tuple(ts)) => Some(ts.as_slice()),
                    _ => None,
                };
                let tys = elems
                    .iter()
                    .enumerate()
                    .map(|(i, e)| self.check_expr(e, exp_elems.and_then(|ts| ts.get(i))))
                    .collect();
                Type::Tuple(tys)
            }
            ExprKind::TupleIndex { base, index } => {
                let base_ty = self.check_expr(base, None);
                if base_ty.is_error() {
                    return Type::Error;
                }
                let inner_ty = match &base_ty {
                    Type::Ref { inner, .. } | Type::Box(inner) => inner.as_ref(),
                    other => other,
                };
                match inner_ty {
                    Type::Tuple(elems) => elems.get(*index).cloned().unwrap_or_else(|| {
                        self.errors.push(Diagnostic::error(
                            "E0219",
                            format!("tuple `{}` has no field `.{}`", base_ty, index),
                            expr.span,
                        ));
                        Type::Error
                    }),
                    Type::Struct(sname) | Type::Generic { name: sname, .. } => {
                        let key = index.to_string();
                        if let Some(info) = self.structs.get(sname) {
                            if let Some((_, fty)) = info.fields.iter().find(|(n, _)| n == &key) {
                                fty.clone()
                            } else {
                                self.errors.push(Diagnostic::error(
                                    "E0219",
                                    format!("struct `{}` has no field `.{}`", sname, index),
                                    expr.span,
                                ));
                                Type::Error
                            }
                        } else {
                            Type::Error
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0220",
                            format!("cannot access tuple field `.{}` on type `{}`", index, base_ty),
                            expr.span,
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::Range { start, end, .. } => {
                let s_ty = self.check_expr(start, Some(&Type::I64));
                self.check_expr(end, Some(&s_ty));
                Type::Generic {
                    name: "Range".to_string(),
                    args: vec![s_ty],
                }
            }
            ExprKind::PathExpr(segments) => {
                if segments.len() >= 2 {
                    let prefix = &segments[segments.len() - 2];
                    let last = &segments[segments.len() - 1];
                    if prefix == "Option" && last == "None" {
                        return expected.cloned().unwrap_or_else(|| Type::Generic {
                            name: "Option".to_string(),
                            args: Vec::new(),
                        });
                    }
                    if let Some(en) = self.env.and_then(|e| e.enums.get(prefix)) {
                        if en.variants.iter().any(|v| v.name == *last) {
                            return Type::Enum(prefix.clone());
                        }
                    }
                    if let Some(ty) = self.check_static_access(last, expr.span) {
                        return ty;
                    }
                    if let Some(sig) = self.functions.get(last) {
                        let effects = self
                            .env
                            .and_then(|e| e.fn_needs.get(last))
                            .cloned()
                            .map(canonicalize_effects)
                            .unwrap_or_default();
                        return Type::FnPtr {
                            params: sig.params.iter().map(|(_, _, t)| t.clone()).collect(),
                            ret: Box::new(sig.return_type.clone()),
                            effects,
                            is_unsafe: sig.is_unsafe,
                            is_extern: sig.is_extern,
                        };
                    }
                    Type::Enum(prefix.clone())
                } else if let Some(name) = segments.first() {
                    if let Some(ty) = self.lookup(name) {
                        ty
                    } else if let Some(ty) = self.check_static_access(name, expr.span) {
                        ty
                    } else {
                        Type::Error
                    }
                } else {
                    Type::Error
                }
            }
            ExprKind::PathCall {
                path: segments,
                args,
                ..
            } => self.check_path_call(segments, args, expected, is_try_operand, expr.span),
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => self.check_method_call(expr.key(), receiver, method, args, expected, is_try_operand, expr.span),
            ExprKind::EnumVariant {
                enum_name,
                variant,
                fields,
            } => {
                let resolved_enum = enum_name.clone().or_else(|| {
                    if let Some(Type::Enum(en)) = expected {
                        Some(en.clone())
                    } else if let Some(env) = self.env {
                        env.enums
                            .values()
                            .find(|ei| ei.variants.iter().any(|v| v.name == *variant))
                            .map(|ei| ei.name.clone())
                    } else {
                        None
                    }
                });
                let Some(ename) = resolved_enum else {
                    self.errors.push(Diagnostic::error(
                        "E0251",
                        format!("unknown enum variant `{}`", variant),
                        expr.span,
                    ));
                    return Type::Error;
                };
                if let Some(ei) = self.env.and_then(|e| e.enums.get(&ename)) {
                    if let Some(vi) = ei.variants.iter().find(|v| v.name == *variant) {
                        match fields {
                            EnumVariantInit::Unit => {}
                            EnumVariantInit::Tuple(es) => {
                                for (i, e) in es.iter().enumerate() {
                                    let exp = vi.tuple_fields.get(i);
                                    self.check_expr(e, exp);
                                }
                            }
                            EnumVariantInit::Struct(fs) => {
                                for (fname, fexpr) in fs {
                                    let exp = vi
                                        .struct_fields
                                        .iter()
                                        .find(|(n, _)| n == fname)
                                        .map(|(_, t)| t);
                                    self.check_expr(fexpr, exp);
                                }
                            }
                        }
                    } else {
                        self.errors.push(Diagnostic::error(
                            "E0251",
                            format!("enum `{}` has no variant `{}`", ename, variant),
                            expr.span,
                        ));
                    }
                }
                Type::Enum(ename)
            }
            ExprKind::Closure { params, body } => {
                let exp_fn = match expected {
                    Some(Type::FnPtr {
                        params: ep,
                        ret: er,
                        ..
                    })
                    | Some(Type::Closure {
                        params: ep,
                        ret: er,
                        ..
                    }) => Some((ep.as_slice(), er.as_ref())),
                    _ => None,
                };
                let mut bound_params: std::collections::HashSet<String> =
                    params.iter().map(|(n, _)| n.clone()).collect();
                let mut captured_names: Vec<String> = Vec::new();
                collect_closure_captures_expr(body, &mut bound_params, &self.scopes, &mut captured_names);
                let captures: Vec<(String, Type)> = captured_names
                    .into_iter()
                    .filter_map(|name| self.lookup(&name).map(|ty| (name, ty)))
                    .collect();

                self.scopes.push(HashMap::new());
                let mut param_tys = Vec::new();
                for (i, (pname, opt_ty)) in params.iter().enumerate() {
                    let pty = if let Some(te) = opt_ty {
                        self.resolve_ty(te).unwrap_or_else(|e| {
                            self.errors.push(e);
                            Type::Error
                        })
                    } else if let Some((ep, _)) = exp_fn {
                        ep.get(i).cloned().unwrap_or(Type::I64)
                    } else {
                        Type::I64
                    };
                    self.insert(pname.clone(), pty.clone());
                    param_tys.push(pty);
                }
                let exp_ret = exp_fn.map(|(_, er)| er.clone());
                // Do NOT inherit enclosing `provide` / `needs` effects or `fails` / `try` contexts silently:
                // infer required effects from the closure body and isolate error propagation.
                let prev_effects = std::mem::take(&mut self.active_effects);
                let prev_collector = self.closure_effect_collector.replace(Vec::new());
                let prev_fails = std::mem::take(&mut self.current_fails);
                let prev_in_try_depth = std::mem::replace(&mut self.in_try_depth, 0);
                let prev_try_collectors = std::mem::take(&mut self.try_error_collectors);
                let prev_expected_return = std::mem::replace(
                    &mut self.expected_return,
                    exp_ret.clone().unwrap_or(Type::Unit),
                );
                let prev_unsafe_depth = self.unsafe_depth;
                self.unsafe_depth = 0;
                let body_ty = self.check_expr(body, exp_ret.as_ref());
                self.unsafe_depth = prev_unsafe_depth;
                self.expected_return = prev_expected_return;
                self.try_error_collectors = prev_try_collectors;
                self.in_try_depth = prev_in_try_depth;
                self.current_fails = prev_fails;
                let collected = self
                    .closure_effect_collector
                    .take()
                    .map(canonicalize_effects)
                    .unwrap_or_default();
                self.closure_effect_collector = prev_collector;
                self.active_effects = prev_effects;
                self.scopes.pop();
                let ret_ty = match exp_ret {
                    Some(er) => {
                        if !body_ty.is_error()
                            && body_ty != Type::Never
                            && !types_compatible(&body_ty, &er)
                        {
                            self.errors.push(
                                Diagnostic::error(
                                    "E0203",
                                    format!(
                                        "mismatched closure return type: expected `{}`, found `{}`",
                                        er, body_ty
                                    ),
                                    body.span,
                                )
                                .with_primary_label(format!(
                                    "expected `{}`, found `{}`",
                                    er, body_ty
                                )),
                            );
                            body_ty
                        } else {
                            er
                        }
                    }
                    None => body_ty,
                };
                Type::Closure {
                    params: param_tys,
                    ret: Box::new(ret_ty),
                    effects: collected,
                    captures: Box::new(captures),
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                let scrut_ty = self.check_expr(scrutinee, None);
                self.check_match_exhaustiveness(&scrut_ty, arms, expr.span);
                let mut result_ty: Option<Type> = None;
                let mut first_arm_span: Option<Span> = None;
                let mut all_never = !arms.is_empty();
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    self.bind_pattern(&arm.pat, &scrut_ty);
                    if let Some(guard) = &arm.guard {
                        let gty = self.check_expr(guard, Some(&Type::Bool));
                        if !gty.is_error() && gty != Type::Bool {
                            self.errors.push(Diagnostic::error(
                                "E0207",
                                format!("match guard must be `bool`, found `{}`", gty),
                                guard.span,
                            ));
                        }
                    }
                    let arm_ty = self.check_expr(&arm.body, expected.or(result_ty.as_ref()));
                    self.scopes.pop();
                    if arm_ty != Type::Never {
                        all_never = false;
                        if !arm_ty.is_error() {
                            if let Some(ref unified_ty) = result_ty {
                                if !types_compatible(&arm_ty, unified_ty) {
                                    let mut diag = Diagnostic::error(
                                        "E0203",
                                        format!(
                                            "`match` arms have incompatible types: expected `{}`, found `{}`",
                                            unified_ty, arm_ty
                                        ),
                                        arm.body.span,
                                    )
                                    .with_primary_label(format!(
                                        "expected `{}`, found `{}`",
                                        unified_ty, arm_ty
                                    ));
                                    if let Some(fspan) = first_arm_span {
                                        diag = diag.with_secondary_span(
                                            fspan,
                                            format!("expected `{}` because of this arm", unified_ty),
                                        );
                                    }
                                    self.errors.push(diag);
                                }
                            } else {
                                result_ty = Some(arm_ty);
                                first_arm_span = Some(arm.body.span);
                            }
                        }
                    }
                }
                if all_never {
                    Type::Never
                } else {
                    result_ty.unwrap_or(Type::Unit)
                }
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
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
                if let Some(eb) = else_branch {
                    let else_expected = if then_ty == Type::Never || then_ty.is_error() {
                        expected
                    } else {
                        expected.or(Some(&then_ty))
                    };
                    let else_ty = self.check_expr(eb, else_expected);
                    if then_ty == Type::Never {
                        else_ty
                    } else if else_ty == Type::Never {
                        then_ty
                    } else {
                        if !then_ty.is_error()
                            && !else_ty.is_error()
                            && !types_compatible(&else_ty, &then_ty)
                        {
                            self.errors.push(
                                Diagnostic::error(
                                    "E0203",
                                    format!(
                                        "`if` and `else` have incompatible types: expected `{}`, found `{}`",
                                        then_ty, else_ty
                                    ),
                                    eb.span,
                                )
                                .with_primary_label(format!(
                                    "expected `{}`, found `{}`",
                                    then_ty, else_ty
                                ))
                                .with_secondary_span(
                                    then_block.span,
                                    format!("expected `{}` because of `then` branch", then_ty),
                                ),
                            );
                        }
                        then_ty
                    }
                } else {
                    Type::Unit
                }
            }
            ExprKind::LoopExpr(body) => {
                self.loop_depth += 1;
                self.check_block(body, None);
                self.loop_depth -= 1;
                expected.cloned().unwrap_or(Type::Unit)
            }
            ExprKind::BlockExpr(block) => self.check_block(block, expected),
            ExprKind::TryOp(inner) => self.check_try_op(inner, expr.span),
            ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            } => {
                self.in_try_depth += 1;
                self.try_error_collectors.push(Vec::new());
                let try_ty = self.check_block(try_block, expected);
                let collected_errs = self.try_error_collectors.pop().unwrap_or_default();
                self.in_try_depth -= 1;

                let catch_err_ty = self.build_catch_error_type(&collected_errs, expr.span);
                self.try_catch_err_types
                    .insert(expr.key(), catch_err_ty.clone());

                self.scopes.push(HashMap::new());
                self.bind_pattern(catch_pat, &catch_err_ty);
                let catch_ty = self.check_block(catch_block, expected.or(Some(&try_ty)));
                self.scopes.pop();

                if try_ty == Type::Never {
                    catch_ty
                } else if catch_ty == Type::Never {
                    try_ty
                } else if !try_ty.is_error()
                    && !catch_ty.is_error()
                    && !types_compatible(&catch_ty, &try_ty)
                {
                    self.errors.push(
                        Diagnostic::error(
                            "E0203",
                            format!(
                                "`try` and `catch` blocks have incompatible types: `try` evaluates to `{}`, `catch` evaluates to `{}`",
                                try_ty, catch_ty
                            ),
                            catch_block.span,
                        )
                        .with_primary_label(format!(
                            "expected `{}`, found `{}`",
                            try_ty, catch_ty
                        ))
                        .with_secondary_span(
                            try_block.span,
                            format!("`try` block has type `{}`", try_ty),
                        ),
                    );
                    try_ty
                } else {
                    try_ty
                }
            }
            ExprKind::Provide { bindings, body } => {
                let prev_effects = self.active_effects.clone();
                let mut bound_effects: std::collections::HashSet<String> =
                    std::collections::HashSet::new();
                for (eff_path, binding_expr) in bindings {
                    let handler_ty = self.check_expr(binding_expr, None);
                    if let Some(eff_name) = eff_path.last() {
                        let effect_exists = self
                            .env
                            .is_some_and(|e| e.effects.contains_key(eff_name));
                        let mut active_binding = ActiveEffectBinding {
                            effect_type_args: HashMap::new(),
                            handler_type: Some(handler_ty.clone()),
                            handler_name: None,
                            handler_span: Some(binding_expr.span),
                            from_needs: false,
                        };
                        if !effect_exists {
                            self.errors.push(Diagnostic::error(
                                "E0502",
                                format!("unknown effect `{}` in `provide`", eff_name),
                                binding_expr.span,
                            ));
                        } else if !handler_ty.is_error() {
                            let handler_info = extract_handler_type_info(&handler_ty);
                            let impl_info = handler_info.as_ref().and_then(|(hname, _)| {
                                self.env.and_then(|e| {
                                    e.effect_impls
                                        .get(&(hname.clone(), eff_name.clone()))
                                        .cloned()
                                })
                            });
                            if let (Some((hname, hmut)), Some(impl_info)) =
                                (handler_info, impl_info)
                            {
                                active_binding.handler_name = Some(hname.clone());
                                active_binding.effect_type_args =
                                    impl_info.effect_type_args.clone();

                                let mut op_names: Vec<&String> = impl_info.methods.keys().collect();
                                op_names.sort();

                                // Requirement 4: reject immutable `&Handler` if any operation requires `&mut self`
                                if hmut == HandlerMutability::SharedRef {
                                    if let Some(mut_op) = op_names
                                        .iter()
                                        .find(|op| impl_info.methods[**op].self_mutable)
                                    {
                                        self.errors.push(
                                            Diagnostic::error(
                                                "E0501",
                                                format!(
                                                    "cannot provide immutable reference `{}` as handler for effect `{}`: operation `{}` requires `&mut self`",
                                                    handler_ty, eff_name, mut_op
                                                ),
                                                binding_expr.span,
                                            )
                                            .with_note(
                                                "provide `&mut <handler>` or an owned handler value instead",
                                                None,
                                            ),
                                        );
                                    }
                                }

                                // Requirement 5: require handler method `needs` from outer scope or earlier bindings
                                for op_name in op_names {
                                    let method_info = &impl_info.methods[op_name];
                                    let mut method_needs: Vec<String> = Vec::new();
                                    if let Some(env) = self.env {
                                        if let Some(ns) = env.fn_needs.get(&method_info.mangled_name)
                                        {
                                            for n in ns {
                                                if !method_needs.contains(n) {
                                                    method_needs.push(n.clone());
                                                }
                                            }
                                        }
                                        if let Some(ns) = env
                                            .impl_method_needs
                                            .get(&(hname.clone(), op_name.clone()))
                                        {
                                            for n in ns {
                                                if !method_needs.contains(n) {
                                                    method_needs.push(n.clone());
                                                }
                                            }
                                        }
                                    }
                                    for needed_eff in method_needs {
                                        self.require_effect(
                                            &needed_eff,
                                            format!(
                                                "handler `{}` for effect `{}` requires effect `{}` in operation `{}`, which is not provided or declared in `needs`",
                                                hname, eff_name, needed_eff, op_name
                                            ),
                                            binding_expr.span,
                                        );
                                    }
                                }
                            } else {
                                self.errors.push(Diagnostic::error(
                                    "E0501",
                                    format!(
                                        "handler of type `{}` does not implement effect `{}`",
                                        handler_ty, eff_name
                                    ),
                                    binding_expr.span,
                                ));
                            }
                        }
                        bound_effects.insert(eff_name.clone());
                        self.active_effects
                            .insert(eff_name.clone(), active_binding);
                    }
                }
                let body_ty = self.check_block(body, expected);
                self.active_effects = prev_effects;

                // Requirement 7: reject async futures whose required effects are scoped to this `provide`
                let mut escaped_frames = Vec::new();
                collect_async_frame_targets(&body_ty, &mut escaped_frames);
                for target_fn in escaped_frames {
                    if let Some(needed) = self.env.and_then(|e| e.fn_needs.get(&target_fn)).cloned()
                    {
                        for eff in &needed {
                            if bound_effects.contains(eff)
                                || !self.active_effects.contains_key(eff)
                            {
                                self.errors.push(Diagnostic::error(
                                    "E0500",
                                    format!(
                                        "async future `{}` requiring effect `{}` cannot escape its `provide` block",
                                        target_fn, eff
                                    ),
                                    body.span,
                                ));
                            }
                        }
                    }
                }
                body_ty
            }
        };
        self.expr_types.insert(expr.key(), ty.clone());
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
                        if !len.is_power_of_two() || !(2..=64).contains(&len) {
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

    #[allow(clippy::too_many_arguments)]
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
                        format!(
                            "SIMD store requires a mutable reference `&mut [{}; N]` or `&mut [{}]`, found `{}`",
                            elem, elem, arr_ref_ty
                        ),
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
                    Type::Slice(s_elem) => {
                        if s_elem.as_ref() != elem {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "SIMD memory element type mismatch: vector has `{}`, slice has `{}`",
                                    elem, s_elem
                                ),
                                arr_expr.span,
                            ));
                        }
                        if let ExprKind::IntLit(off) = offset_expr.kind {
                            if off < 0 {
                                self.errors.push(Diagnostic::error(
                                    "E0233",
                                    format!(
                                        "out-of-bounds SIMD access: negative offset {} on slice",
                                        off
                                    ),
                                    offset_expr.span,
                                ));
                            }
                        }
                    }
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("SIMD load/store expects reference to array or slice, found `&{}`", other),
                            arr_expr.span,
                        ));
                    }
                }
            }
            other => {
                self.errors.push(Diagnostic::error(
                    "E0226",
                    format!("SIMD load/store expects reference to array or slice, found `{}`", other),
                    arr_expr.span,
                ));
            }
        }
    }

    fn check_call(
        &mut self,
        callee: &str,
        type_args: &[TypeExpr],
        args: &[Expr],
        expected: Option<&Type>,
        is_try_operand: bool,
        span: Span,
    ) -> Type {
        // Built-in intrinsics
        if is_simd_builtin(callee) {
            return self.check_simd_call(callee, args, expected, span);
        }
        self.check_unsafe_builtin(callee, span);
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
                if !type_args.is_empty() && args.is_empty() {
                    if type_args.len() != 1 {
                        self.errors.push(Diagnostic::error(
                            "E0225",
                            format!(
                                "`{}` expects 1 type argument, found {}",
                                callee,
                                type_args.len()
                            ),
                            span,
                        ));
                    } else if let Err(e) = self.resolve_ty(&type_args[0]) {
                        self.errors.push(e);
                    }
                    return Type::I64;
                }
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
                        if !self.type_params.contains(type_name)
                            && resolve_named_type(type_name, self.structs, args[0].span).is_err()
                        {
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
            "mem_read" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                if let Some(ta) = type_args.first() {
                    return match self.resolve_ty(ta) {
                        Ok(t) => t,
                        Err(e) => {
                            self.errors.push(e);
                            Type::Error
                        }
                    };
                }
                return expected.cloned().unwrap_or(Type::I64);
            }
            "mem_write" => {
                let elem_ty = if let Some(ta) = type_args.first() {
                    match self.resolve_ty(ta) {
                        Ok(t) => Some(t),
                        Err(e) => {
                            self.errors.push(e);
                            None
                        }
                    }
                } else {
                    None
                };
                if args.len() != 3 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`mem_write` expects 3 arguments, found {}", args.len()),
                        span,
                    ));
                    return Type::Unit;
                }
                let p_ty = self.check_expr(&args[0], Some(&Type::U64));
                let i_ty = self.check_expr(&args[1], Some(&Type::I64));
                let v_ty = self.check_expr(&args[2], elem_ty.as_ref());
                if !types_compatible(&p_ty, &Type::U64) {
                    self.errors.push(Diagnostic::error(
                        "E0205",
                        format!("argument 1 of `mem_write` expects `u64`, found `{}`", p_ty),
                        args[0].span,
                    ));
                }
                if !types_compatible(&i_ty, &Type::I64) {
                    self.errors.push(Diagnostic::error(
                        "E0205",
                        format!("argument 2 of `mem_write` expects `i64`, found `{}`", i_ty),
                        args[1].span,
                    ));
                }
                if let Some(ref et) = elem_ty {
                    if !types_compatible(&v_ty, et) {
                        self.errors.push(Diagnostic::error(
                            "E0205",
                            format!("argument 3 of `mem_write` expects `{}`, found `{}`", et, v_ty),
                            args[2].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "mem_ref" | "mem_ref_mut" => {
                let mutable = callee == "mem_ref_mut";
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                let inner = if let Some(ta) = type_args.first() {
                    match self.resolve_ty(ta) {
                        Ok(t) => t,
                        Err(e) => {
                            self.errors.push(e);
                            Type::Error
                        }
                    }
                } else if let Some(Type::Ref { inner, .. }) = expected {
                    (**inner).clone()
                } else {
                    Type::I64
                };
                return Type::Ref {
                    mutable,
                    inner: Box::new(inner),
                };
            }
            "mem_slice" | "mem_slice_mut" => {
                let mutable = callee == "mem_slice_mut";
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                let elem = if let Some(ta) = type_args.first() {
                    match self.resolve_ty(ta) {
                        Ok(t) => t,
                        Err(e) => {
                            self.errors.push(e);
                            Type::Error
                        }
                    }
                } else if let Some(Type::Ref { inner, .. }) = expected {
                    if let Type::Slice(e) = inner.as_ref() {
                        (**e).clone()
                    } else {
                        Type::U8
                    }
                } else {
                    Type::U8
                };
                return Type::Ref {
                    mutable,
                    inner: Box::new(Type::Slice(Box::new(elem))),
                };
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
            "sys_random_u64" | "sys_hash_seed_u64" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::U64;
            }
            "sys_tcp_socket_create" => {
                self.check_builtin_args(callee, args, &[Type::Bool], span);
                return Type::I64;
            }
            "sys_tcp_listen_loopback" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_tcp_local_port" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_sockaddr_ipv4_loopback" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_uring_probe" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sys_uring_create_with_config" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64, Type::I64], span);
                return Type::U64;
            }
            "sys_uring_create" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::U64;
            }
            "sys_uring_setup_flags" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_sq_entries" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_set_next_sqe_flags" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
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
            "sys_uring_register_files" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_uring_unregister_files" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_register_files_update" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::U64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_pbuf_ring_create" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::U64;
            }
            "sys_uring_pbuf_ring_add" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_pbuf_ring_advance" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_pbuf_ring_destroy" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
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
            "sys_uring_prep_accept" | "sys_uring_prep_accept_multishot" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_connect" => {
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
            "sys_uring_prep_recv" | "sys_uring_prep_send" => {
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
            "sys_uring_prep_recv_buf_select" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_recv_multishot" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_send_zc" => {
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
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_poll_add" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_timeout" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_splice" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_async_cancel" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::I64, Type::U64],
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
            "sys_uring_peek_batch_cqe" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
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
                        if let Some(needed) =
                            self.env.and_then(|e| e.fn_needs.get(target_fn)).cloned()
                        {
                            for eff in &needed {
                                self.require_effect(
                                    eff,
                                    format!(
                                        "`block_on` on async future `{}` requires effect `{}` which is not provided or declared in `needs`",
                                        target_fn, eff
                                    ),
                                    args[0].span,
                                );
                            }
                        }
                        return self
                            .functions
                            .get(target_fn)
                            .map(|sig| sig.return_type.clone())
                            .unwrap_or(Type::Unit);
                    }
                    Type::Struct(s) if self.functions.contains_key(&format!("__poll_{}", s)) => {
                        return self
                            .structs
                            .get(s)
                            .and_then(|st| {
                                st.fields
                                    .iter()
                                    .find(|(fname, _)| fname == "__result")
                                    .map(|(_, fty)| fty.clone())
                            })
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
                let (expected_param_ty, async_worker_name) = match &args[0].kind {
                    ExprKind::Ident(fn_name) => {
                        if let Some(sig) = self.functions.get(fn_name) {
                            if sig.is_extern && self.unsafe_depth == 0 {
                                self.errors.push(
                                    Diagnostic::error(
                                        "E0403",
                                        format!(
                                            // SAFETY-REVIEW: diagnostic string enforcing E0403 unsafe boundary.
                                            "spawning extern FFI worker `{}` in `{}` requires an `unsafe` block or `unsafe fn`",
                                            fn_name, callee
                                        ),
                                        args[0].span,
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
                                            // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                                            "spawning unsafe worker `{}` in `{}` requires an `unsafe` block or `unsafe fn`",
                                            fn_name, callee
                                        ),
                                        args[0].span,
                                    )
                                    .with_note(
                                        "caller must uphold the worker function's safety invariants inside `unsafe`",
                                        Some(sig.span),
                                    ),
                                );
                            }

                            if let Some(worker_needs) =
                                self.env.and_then(|e| e.fn_needs.get(fn_name)).cloned()
                            {
                                if is_scoped {
                                    self.check_spawn_scoped_effects(
                                        fn_name,
                                        &worker_needs,
                                        args[0].span,
                                    );
                                } else {
                                    for eff in &worker_needs {
                                        self.errors.push(Diagnostic::error(
                                            "E0500",
                                            format!(
                                                "detached worker function `{}` in `spawn_detached` cannot require effect `{}`",
                                                fn_name, eff
                                            ),
                                            args[0].span,
                                        ));
                                    }
                                }
                            }

                            if let Some(worker_fails) =
                                self.env.and_then(|e| e.fn_fails.get(fn_name)).cloned()
                            {
                                if !worker_fails.is_empty() {
                                    let fail_list: Vec<String> =
                                        worker_fails.iter().map(|t| t.to_string()).collect();
                                    self.errors.push(
                                        Diagnostic::error(
                                            "E0226",
                                            format!(
                                                "worker function `{}` in `{}` declares `fails {}`, which cannot be propagated across `{}`",
                                                fn_name,
                                                callee,
                                                fail_list.join(", "),
                                                callee
                                            ),
                                            args[0].span,
                                        )
                                        .with_note(
                                            "handle errors inside the worker function or report them via a Channel/Mutex before spawning",
                                            Some(sig.span),
                                        ),
                                    );
                                }
                            }

                            if sig.params.len() != 1 {
                                self.errors.push(Diagnostic::error(
                                    "E0225",
                                    format!(
                                        "worker function `{}` passed to `{}` must take exactly 1 parameter, found {}",
                                        fn_name, callee, sig.params.len()
                                    ),
                                    args[0].span,
                                ));
                                (None, None)
                            } else {
                                let async_name = if sig.is_async {
                                    Some(fn_name.clone())
                                } else {
                                    None
                                };
                                (Some(sig.params[0].2.clone()), async_name)
                            }
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0227",
                                format!("undefined worker function `{}` in `{}`", fn_name, callee),
                                args[0].span,
                            ));
                            (None, None)
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects a worker function identifier as its first argument", callee),
                            args[0].span,
                        ));
                        (None, None)
                    }
                };
                let actual_arg_ty = self.check_expr(&args[1], expected_param_ty.as_ref());
                if let Some(ref exp_ty) = expected_param_ty {
                    if !actual_arg_ty.is_error()
                        && !exp_ty.is_error()
                        && !types_compatible(&actual_arg_ty, exp_ty)
                    {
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
                if self.check_concurrency_bounds {
                    let empty_enums = HashMap::new();
                    let empty_sg = HashMap::new();
                    let cctx = ConcurrencyCtx {
                        structs: self.structs,
                        enums: self.env.map(|e| &e.enums).unwrap_or(&empty_enums),
                        trait_impls: self.trait_impls,
                        struct_generics: self.env.map(|e| &e.struct_generics).unwrap_or(&empty_sg),
                        type_param_bounds: &self.type_param_bounds,
                    };
                    if !actual_arg_ty.is_error() {
                        let check_res = match &actual_arg_ty {
                            Type::Ref {
                                mutable: false,
                                inner,
                            } => check_type_sync(inner, &cctx),
                            _ => check_type_send(&actual_arg_ty, &cctx),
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
                    if let Some(ref wname) = async_worker_name {
                        let frame_ty = Type::Struct(format!("__AsyncFrame_{}", wname));
                        if let Err(violation) = check_type_send(&frame_ty, &cctx) {
                            self.errors.push(build_trait_violation_diagnostic(
                                callee,
                                &frame_ty,
                                &violation,
                                args[0].span,
                            ));
                        }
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
                    let empty_enums = HashMap::new();
                    let empty_sg = HashMap::new();
                    let cctx = ConcurrencyCtx {
                        structs: self.structs,
                        enums: self.env.map(|e| &e.enums).unwrap_or(&empty_enums),
                        trait_impls: self.trait_impls,
                        struct_generics: self.env.map(|e| &e.struct_generics).unwrap_or(&empty_sg),
                        type_param_bounds: &self.type_param_bounds,
                    };
                    if let Err(violation) = check_type_send(&val_ty, &cctx) {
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
            | "task_rt_cancel" | "task_rt_handle_destroy" | "task_rt_waker_wake"
            | "task_rt_cancel_token_cancel" | "task_rt_cancel_token_destroy"
            | "task_rt_scope_cancel" | "task_rt_io_op_destroy" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::Unit;
            }
            "task_rt_io_op_destroy_owned" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::U64], span);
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
            | "task_rt_cancel_token_is_cancelled" | "task_rt_scope_is_cancelled" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::Bool;
            }
            "task_rt_current_cancelled" | "task_rt_coop_tick" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sync_mutex_get" | "sync_rwlock_get" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sync_mutex_set" | "sync_rwlock_set" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Unit;
            }
            "sync_sem_available" | "sync_latch_count"
            | "sync_chan_len" | "task_rt_worker_count" | "task_rt_steal_count"
            | "task_rt_join" | "task_rt_scope_task_count" | "task_rt_reactor_backend"
            | "task_rt_io_op_result" => {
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
            "sync_chan_recv" | "sync_chan_try_recv" | "task_rt_try_join"
            | "task_rt_block_on_poll" | "task_rt_io_op_poll"
            | "task_rt_io_op_set_waker" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "task_rt_io_timer_start"
            | "task_rt_io_tcp_accept_start"
            | "task_rt_io_tcp_connect_loopback_start"
            | "task_rt_io_file_size_start" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64], span);
                return Type::U64;
            }
            "task_rt_io_tcp_connect_start" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::U64;
            }
            "task_rt_io_file_open_start" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::U64;
            }
            "task_rt_io_tcp_read_start" | "task_rt_io_tcp_write_start" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::U64],
                    span,
                );
                return Type::U64;
            }
            "task_rt_io_file_read_start" | "task_rt_io_file_write_start" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::U64;
            }
            "task_rt_race_two" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::U64, Type::U64, Type::U64, Type::U64],
                    span,
                );
                return Type::Unit;
            }
            "task_rt_with_timeout" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::U64, Type::I64, Type::U64],
                    span,
                );
                return Type::Unit;
            }
            "task_rt_default" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::U64;
            }
            "task_rt_scope_create" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::U64;
            }
            "task_rt_scope_spawn"
            | "task_rt_scope_spawn_poll"
            | "task_rt_scope_spawn_poll_result"
            | "task_rt_scope_spawn_blocking" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::U64], span);
                return Type::Unit;
            }
            "task_rt_scope_join_all" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::Unit;
            }
            "task_rt_cancel_token_create" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::U64;
            }
            "task_rt_spawn" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::U64], span);
                return Type::U64;
            }
            "task_rt_spawn_with_cancel"
            | "task_rt_spawn_poll"
            | "task_rt_spawn_poll_result"
            | "task_rt_spawn_blocking" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::U64, Type::U64],
                    span,
                );
                return Type::U64;
            }
            "print" | "println" => {
                for a in args {
                    self.check_expr(a, None);
                }
                return Type::Unit;
            }
            "Some" => {
                let inner = if let Some(arg) = args.first() {
                    let exp_inner = match expected {
                        Some(Type::Generic { name, args: ga }) if name == "Option" => ga.first(),
                        _ => None,
                    };
                    self.check_expr(arg, exp_inner)
                } else {
                    Type::Error
                };
                return Type::Generic {
                    name: "Option".to_string(),
                    args: vec![inner],
                };
            }
            "Ok" | "Err" => {
                for a in args {
                    self.check_expr(a, None);
                }
                return expected.cloned().unwrap_or_else(|| Type::Generic {
                    name: "Result".to_string(),
                    args: Vec::new(),
                });
            }
            _ => {}
        }

        // Check local closure / FnPtr variable call
        if let Some(local_ty) = self.lookup(callee) {
            if let Ok(target) = CallableTarget::from_type(local_ty) {
                return self.check_callable_call(target, Some(callee), args, is_try_operand, span);
            }
        }

        // Check tuple struct constructor call (e.g. `UserId(42)`)
        if self.env.is_some_and(|e| e.struct_is_tuple.get(callee) == Some(&true)) {
            if let Some(info) = self.structs.get(callee) {
                for (arg, (_, fty)) in args.iter().zip(info.fields.iter()) {
                    let actual = self.check_expr(arg, Some(fty));
                    if !types_compatible(&actual, fty) {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch in tuple struct `{}`: expected `{}`, found `{}`",
                                callee, fty, actual
                            ),
                            arg.span,
                        ));
                    }
                }
                return Type::Struct(callee.to_string());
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
            if !types_compatible(&actual, expected_ty) {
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

        // Check effect capability propagation if callee declares `needs`
        if let Some(needed) = self.env.and_then(|e| e.fn_needs.get(callee)).cloned() {
            for eff in &needed {
                self.require_effect(
                    eff,
                    format!(
                        "call to `{}` requires effect `{}` which is not provided or declared in `needs`",
                        callee, eff
                    ),
                    span,
                );
            }
        }

        // Enforce `fails` clause on fallible function calls
        if let Some(fail_tys) = self.env.and_then(|e| e.fn_fails.get(callee)).cloned() {
            self.check_call_fails(
                &format!("function `{}`", callee),
                &fail_tys,
                is_try_operand,
                span,
            );
        }

        if sig.is_async {
            Type::Struct(format!("__AsyncFrame_{}", sig.name))
        } else {
            sig.return_type.clone()
        }
    }

    fn check_match_exhaustiveness(&mut self, scrut_ty: &Type, arms: &[MatchArm], span: Span) {
        let ctx = exhaustiveness::ExhaustivenessCtx {
            structs: self.structs,
            env: self.env,
        };
        exhaustiveness::check_match_exhaustiveness(
            &ctx,
            scrut_ty,
            arms,
            span,
            &mut self.errors,
            &mut self.warnings,
        );
    }

    fn check_path_call(
        &mut self,
        segments: &[String],
        args: &[Expr],
        expected: Option<&Type>,
        is_try_operand: bool,
        span: Span,
    ) -> Type {
        if segments.len() >= 2 {
            let prefix = &segments[segments.len() - 2];
            let method = &segments[segments.len() - 1];

            // 1. Effect operation call: `EffectName::op(args)`
            if let Some(eff) = self.env.and_then(|e| e.effects.get(prefix)).cloned() {
                self.require_effect(
                    prefix,
                    format!(
                        "effect operation `{}::{}` requires effect `{}` in `needs` or an enclosing `provide` block",
                        prefix, method, prefix
                    ),
                    span,
                );
                if let Some(op_sig) = eff.operations.get(method) {
                    if op_sig.is_unsafe && self.unsafe_depth == 0 {
                        self.errors.push(
                            Diagnostic::error(
                                "E0402",
                                format!(
                                    // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                                    "call to unsafe effect operation `{}::{}` requires an `unsafe` block or `unsafe fn`",
                                    prefix, method
                                ),
                                span,
                            )
                            .with_note(
                                "caller must uphold the effect operation's safety invariants inside `unsafe`",
                                Some(op_sig.span),
                            ),
                        );
                    }
                    if args.len() != op_sig.params.len() {
                        self.errors.push(Diagnostic::error(
                            "E0225",
                            format!(
                                "effect operation `{}::{}` expects {} argument(s), found {}",
                                prefix,
                                method,
                                op_sig.params.len(),
                                args.len()
                            ),
                            span,
                        ));
                    }
                    let mut subst: HashMap<String, Type> = self
                        .active_effects
                        .get(prefix)
                        .map(|b| b.effect_type_args.clone())
                        .unwrap_or_default();
                    if let Some(exp) = expected {
                        infer_type_params(&op_sig.return_type, exp, &mut subst);
                    }
                    for (arg, (_, _, pty)) in args.iter().zip(op_sig.params.iter()) {
                        let exp_pty = subst_type_params(pty, &subst);
                        let actual = self.check_expr(arg, Some(&exp_pty));
                        infer_type_params(pty, &actual, &mut subst);
                        let resolved_pty = subst_type_params(pty, &subst);
                        if !types_compatible(&actual, &resolved_pty) {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "argument type mismatch in `{}::{}`: expected `{}`, found `{}`",
                                    prefix, method, resolved_pty, actual
                                ),
                                arg.span,
                            ));
                        }
                    }
                    for arg in args.iter().skip(op_sig.params.len()) {
                        self.check_expr(arg, None);
                    }
                    if let Some(binding) = self.active_effects.get_mut(prefix) {
                        if binding.from_needs {
                            for gp in &eff.generics {
                                if let Some(inferred_ty) = subst.get(gp) {
                                    if !inferred_ty.is_error()
                                        && !matches!(inferred_ty, Type::TypeParam(_))
                                    {
                                        binding
                                            .effect_type_args
                                            .entry(gp.clone())
                                            .or_insert_with(|| inferred_ty.clone());
                                        self.inferred_needs_effect_args
                                            .entry(prefix.clone())
                                            .or_default()
                                            .entry(gp.clone())
                                            .or_insert_with(|| inferred_ty.clone());
                                    }
                                }
                            }
                        }
                    }
                    return subst_type_params(&op_sig.return_type, &subst);
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0502",
                        format!("effect `{}` has no operation `{}`", prefix, method),
                        span,
                    ));
                    for a in args {
                        self.check_expr(a, None);
                    }
                    return Type::Error;
                }
            }

            // 2. Enum tuple variant constructor: `Enum::Variant(args)`
            if let Some(en) = self.env.and_then(|e| e.enums.get(prefix)) {
                if let Some(v) = en.variants.iter().find(|v| v.name == *method) {
                    for (arg, fty) in args.iter().zip(v.tuple_fields.iter()) {
                        let actual = self.check_expr(arg, Some(fty));
                        if !types_compatible(&actual, fty) {
                            self.errors.push(Diagnostic::error(
                                "E0226",
                                format!(
                                    "argument type mismatch in `{}::{}`: expected `{}`, found `{}`",
                                    prefix, method, fty, actual
                                ),
                                arg.span,
                            ));
                        }
                    }
                    return Type::Enum(prefix.clone());
                }
            }

            // 3. Built-in Option/Result/Vec/Map/Set/String/Box constructors
            match (prefix.as_str(), method.as_str()) {
                ("Option", "Some") => {
                    let inner = args
                        .first()
                        .map(|a| self.check_expr(a, None))
                        .unwrap_or(Type::Error);
                    return Type::Generic {
                        name: "Option".to_string(),
                        args: vec![inner],
                    };
                }
                ("Vec", "new") | ("Map", "new") | ("Set", "new") => {
                    for a in args {
                        self.check_expr(a, None);
                    }
                    return expected.cloned().unwrap_or_else(|| Type::Generic {
                        name: prefix.clone(),
                        args: Vec::new(),
                    });
                }
                ("Box", "new") => {
                    let inner = args
                        .first()
                        .map(|a| self.check_expr(a, None))
                        .unwrap_or(Type::Error);
                    return Type::Box(Box::new(inner));
                }
                ("String", "from") => {
                    for a in args {
                        self.check_expr(a, Some(&Type::Str));
                    }
                    return Type::Str;
                }
                _ => {}
            }

            // 4. Associated function on impl block: `Type::method(args)`
            if let Some(sig) = self
                .env
                .and_then(|e| e.impl_methods.get(&(prefix.clone(), method.clone())))
                .cloned()
            {
                if sig.is_unsafe && self.unsafe_depth == 0 {
                    self.errors.push(
                        Diagnostic::error(
                            "E0402",
                            format!(
                                // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                                "call to unsafe associated function `{}::{}` requires an `unsafe` block or `unsafe fn`",
                                prefix, method
                            ),
                            span,
                        )
                        .with_note(
                            "caller must uphold the function's safety invariants inside `unsafe`",
                            Some(sig.span),
                        ),
                    );
                }
                for (arg, (_, _, pty)) in args.iter().zip(sig.params.iter()) {
                    let actual = self.check_expr(arg, Some(pty));
                    if !types_compatible(&actual, pty) {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch in `{}::{}`: expected `{}`, found `{}`",
                                prefix, method, pty, actual
                            ),
                            arg.span,
                        ));
                    }
                }
                if let Some(needed) = self
                    .env
                    .and_then(|e| e.impl_method_needs.get(&(prefix.clone(), method.clone())))
                    .cloned()
                {
                    for eff in &needed {
                        self.require_effect(
                            eff,
                            format!(
                                "call to `{}::{}` requires effect `{}` which is not provided or declared in `needs`",
                                prefix, method, eff
                            ),
                            span,
                        );
                    }
                }
                if let Some(fail_tys) = self
                    .env
                    .and_then(|e| e.impl_method_fails.get(&(prefix.clone(), method.clone())))
                    .cloned()
                {
                    self.check_call_fails(
                        &format!("associated function `{}::{}`", prefix, method),
                        &fail_tys,
                        is_try_operand,
                        span,
                    );
                }
                return sig.return_type.clone();
            }

            // 5. Module-qualified function call: `mod::fn_name(args)`
            if self.functions.contains_key(method) {
                return self.check_call(method, &[], args, expected, is_try_operand, span);
            }
        }

        // Fallback: check args and return expected or Error
        for a in args {
            self.check_expr(a, None);
        }
        let path_str = segments.join("::");
        self.errors.push(Diagnostic::error(
            "E0227",
            format!("undefined function or constructor `{}`", path_str),
            span,
        ));
        Type::Error
    }

    fn record_and_validate_method_receiver(
        &mut self,
        expr_id: (ModuleId, LocalExprId),
        recv_ty: &Type,
        mode: ReceiverMode,
        method_desc: &str,
        span: Span,
    ) {
        self.method_receiver_modes.insert(expr_id, mode);
        if mode == ReceiverMode::MutRef && receiver_has_immutable_ref(recv_ty) {
            self.errors.push(Diagnostic::error(
                "E0304",
                format!(
                    "cannot mutate through immutable reference `{}` when calling `{}`",
                    recv_ty, method_desc
                ),
                span,
            ));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_method_call(
        &mut self,
        expr_id: (ModuleId, LocalExprId),
        receiver: &Expr,
        method: &str,
        args: &[Expr],
        expected: Option<&Type>,
        is_try_operand: bool,
        span: Span,
    ) -> Type {
        let recv_ty = self.check_expr(receiver, None);
        if recv_ty.is_error() {
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Error;
        }
        let mut base_ty = recv_ty.clone();
        while let Type::Ref { inner, .. } | Type::Box(inner) = base_ty {
            base_ty = *inner;
        }
        let type_name = match &base_ty {
            Type::Struct(n) | Type::Enum(n) | Type::Generic { name: n, .. } => Some(n.as_str()),
            _ => None,
        };

        // 0. Mangled lowered method function `Type__method`
        if let Some(tname) = type_name {
            let mangled = format!("{}__{}", tname, method);
            if let Some(sig) = self.functions.get(&mangled).cloned() {
                if sig.is_unsafe && self.unsafe_depth == 0 {
                    self.errors.push(
                        Diagnostic::error(
                            "E0402",
                            format!(
                                // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                                "call to unsafe method `{}::{}` requires an `unsafe` block or `unsafe fn`",
                                tname, method
                            ),
                            span,
                        )
                        .with_note(
                            "caller must uphold the method's safety invariants inside `unsafe`",
                            Some(sig.span),
                        ),
                    );
                }
                let recv_mode = sig
                    .params
                    .first()
                    .map(|(_, is_mut, pty)| receiver_mode_from_param(*is_mut, pty))
                    .unwrap_or(ReceiverMode::SharedRef);
                self.record_and_validate_method_receiver(
                    expr_id,
                    &recv_ty,
                    recv_mode,
                    &format!("{}::{}", tname, method),
                    span,
                );
                let autoref = sig.params.first().and_then(|(_, _, pty)| match pty {
                    Type::Ref { mutable, .. } if !matches!(recv_ty, Type::Ref { .. }) => Some(*mutable),
                    _ => None,
                });
                self.method_resolutions.insert(expr_id, (mangled.clone(), autoref));
                let non_self_params = if sig.params.len() > 1 { &sig.params[1..] } else { &[] };
                for (arg, (_, _, pty)) in args.iter().zip(non_self_params.iter()) {
                    let actual = self.check_expr(arg, Some(pty));
                    if !types_compatible(&actual, pty) {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch in method `{}`: expected `{}`, found `{}`",
                                method, pty, actual
                            ),
                            arg.span,
                        ));
                    }
                }
                if let Some(needed) = self.env.and_then(|e| e.fn_needs.get(&mangled)).cloned() {
                    for eff in &needed {
                        self.require_effect(
                            eff,
                            format!(
                                "call to method `{}::{}` requires effect `{}` which is not provided or declared in `needs`",
                                tname, method, eff
                            ),
                            span,
                        );
                    }
                }
                if let Some(fail_tys) = self.env.and_then(|e| e.fn_fails.get(&mangled)).cloned() {
                    self.check_call_fails(
                        &format!("method `{}::{}`", tname, method),
                        &fail_tys,
                        is_try_operand,
                        span,
                    );
                }
                return sig.return_type.clone();
            }
        }

        // 1. User-defined `impl` method
        if let Some(tname) = type_name {
            if let Some(sig) = self
                .env
                .and_then(|e| e.impl_methods.get(&(tname.to_string(), method.to_string())))
                .cloned()
            {
                if sig.is_unsafe && self.unsafe_depth == 0 {
                    self.errors.push(
                        Diagnostic::error(
                            "E0402",
                            format!(
                                // SAFETY-REVIEW: diagnostic string enforcing E0402 unsafe boundary.
                                "call to unsafe method `{}::{}` requires an `unsafe` block or `unsafe fn`",
                                tname, method
                            ),
                            span,
                        )
                        .with_note(
                            "caller must uphold the method's safety invariants inside `unsafe`",
                            Some(sig.span),
                        ),
                    );
                }
                let recv_mode = sig
                    .params
                    .iter()
                    .find(|(n, _, _)| n == "self")
                    .map(|(_, is_mut, pty)| receiver_mode_from_param(*is_mut, pty))
                    .unwrap_or(ReceiverMode::SharedRef);
                self.record_and_validate_method_receiver(
                    expr_id,
                    &recv_ty,
                    recv_mode,
                    &format!("{}::{}", tname, method),
                    span,
                );
                let non_self_params: Vec<&(String, bool, Type)> = sig
                    .params
                    .iter()
                    .filter(|(n, _, _)| n != "self")
                    .collect();
                for (arg, (_, _, pty)) in args.iter().zip(non_self_params.iter()) {
                    let actual = self.check_expr(arg, Some(pty));
                    if !types_compatible(&actual, pty) {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!(
                                "argument type mismatch in method `{}`: expected `{}`, found `{}`",
                                method, pty, actual
                            ),
                            arg.span,
                        ));
                    }
                }
                if let Some(needed) = self
                    .env
                    .and_then(|e| {
                        e.impl_method_needs
                            .get(&(tname.to_string(), method.to_string()))
                    })
                    .cloned()
                {
                    for eff in &needed {
                        self.require_effect(
                            eff,
                            format!(
                                "call to method `{}::{}` requires effect `{}` which is not provided or declared in `needs`",
                                tname, method, eff
                            ),
                            span,
                        );
                    }
                }
                if let Some(fail_tys) = self
                    .env
                    .and_then(|e| {
                        e.impl_method_fails
                            .get(&(tname.to_string(), method.to_string()))
                    })
                    .cloned()
                {
                    self.check_call_fails(
                        &format!("method `{}::{}`", tname, method),
                        &fail_tys,
                        is_try_operand,
                        span,
                    );
                }
                return sig.return_type.clone();
            }
        }

        // 2. Built-in collection, iterator, Option, and primitive methods
        match &base_ty {
            Type::Generic { name, args: gargs } if name == "Vec" => {
                let elem = gargs.first().cloned().unwrap_or(Type::I64);
                match method {
                    "push" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Vec::push",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, Some(&elem));
                        }
                        return Type::Unit;
                    }
                    "pop" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Vec::pop",
                            span,
                        );
                        return Type::Generic { name: "Option".to_string(), args: vec![elem] };
                    }
                    "len" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Vec::len",
                            span,
                        );
                        return Type::U64;
                    }
                    "is_empty" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Vec::is_empty",
                            span,
                        );
                        return Type::Bool;
                    }
                    "get" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Vec::get",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, Some(&Type::U64));
                        }
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![Type::Ref {
                                mutable: false,
                                inner: Box::new(elem),
                            }],
                        };
                    }
                    "get_mut" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Vec::get_mut",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, Some(&Type::U64));
                        }
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![Type::Ref {
                                mutable: true,
                                inner: Box::new(elem),
                            }],
                        };
                    }
                    "get_cloned" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Vec::get_cloned",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, Some(&Type::U64));
                        }
                        return Type::Generic { name: "Option".to_string(), args: vec![elem] };
                    }
                    "iter" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Vec::iter",
                            span,
                        );
                        return Type::Generic { name: "Iter".to_string(), args: vec![elem] };
                    }
                    "iter_mut" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Vec::iter_mut",
                            span,
                        );
                        return Type::Generic { name: "IterMut".to_string(), args: vec![elem] };
                    }
                    "into_iter" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            "Vec::into_iter",
                            span,
                        );
                        return Type::Generic { name: "IntoIter".to_string(), args: vec![elem] };
                    }
                    "retain" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Vec::retain",
                            span,
                        );
                        let pred_ty = Type::FnPtr {
                            params: vec![Type::Ref {
                                mutable: false,
                                inner: Box::new(elem),
                            }],
                            ret: Box::new(Type::Bool),
                            effects: Vec::new(),
                            is_unsafe: false,
                            is_extern: false,
                        };
                        for a in args {
                            self.check_expr(a, Some(&pred_ty));
                        }
                        return Type::Unit;
                    }
                    "filter_cloned" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Vec::filter_cloned",
                            span,
                        );
                        let pred_ty = Type::FnPtr {
                            params: vec![Type::Ref {
                                mutable: false,
                                inner: Box::new(elem.clone()),
                            }],
                            ret: Box::new(Type::Bool),
                            effects: Vec::new(),
                            is_unsafe: false,
                            is_extern: false,
                        };
                        for a in args {
                            self.check_expr(a, Some(&pred_ty));
                        }
                        return Type::Generic { name: "Vec".to_string(), args: vec![elem] };
                    }
                    _ => {}
                }
            }
            Type::Generic { name, args: gargs } if name == "Map" => {
                let k = gargs.first().cloned().unwrap_or(Type::Str);
                let v = gargs.get(1).cloned().unwrap_or(Type::I64);
                match method {
                    "insert" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Map::insert",
                            span,
                        );
                        if let Some(a0) = args.first() {
                            self.check_expr(a0, Some(&k));
                        }
                        if let Some(a1) = args.get(1) {
                            self.check_expr(a1, Some(&v));
                        }
                        return Type::Generic { name: "Option".to_string(), args: vec![v] };
                    }
                    "get" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::get",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, None);
                        }
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![Type::Ref {
                                mutable: false,
                                inner: Box::new(v),
                            }],
                        };
                    }
                    "get_mut" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Map::get_mut",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, None);
                        }
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![Type::Ref {
                                mutable: true,
                                inner: Box::new(v),
                            }],
                        };
                    }
                    "get_cloned" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::get_cloned",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, None);
                        }
                        return Type::Generic { name: "Option".to_string(), args: vec![v] };
                    }
                    "remove" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Map::remove",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, None);
                        }
                        return Type::Generic { name: "Option".to_string(), args: vec![v] };
                    }
                    "len" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::len",
                            span,
                        );
                        return Type::U64;
                    }
                    "is_empty" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::is_empty",
                            span,
                        );
                        return Type::Bool;
                    }
                    "keys" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::keys",
                            span,
                        );
                        return Type::Generic { name: "Iter".to_string(), args: vec![k] };
                    }
                    "values" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::values",
                            span,
                        );
                        return Type::Generic { name: "Iter".to_string(), args: vec![v] };
                    }
                    "iter" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Map::iter",
                            span,
                        );
                        return Type::Generic {
                            name: "Iter".to_string(),
                            args: vec![Type::Tuple(vec![k, v])],
                        };
                    }
                    "iter_mut" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            "Map::iter_mut",
                            span,
                        );
                        return Type::Generic {
                            name: "IterMut".to_string(),
                            args: vec![Type::Tuple(vec![k, v])],
                        };
                    }
                    "into_iter" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            "Map::into_iter",
                            span,
                        );
                        return Type::Generic {
                            name: "IntoIter".to_string(),
                            args: vec![Type::Tuple(vec![k, v])],
                        };
                    }
                    _ => {}
                }
            }
            Type::Generic { name, args: gargs }
                if matches!(name.as_str(), "Iter" | "IterMut" | "IntoIter") =>
            {
                let elem = gargs.first().cloned().unwrap_or(Type::I64);
                let yielded = match name.as_str() {
                    "Iter" => Type::Ref {
                        mutable: false,
                        inner: Box::new(elem.clone()),
                    },
                    "IterMut" => Type::Ref {
                        mutable: true,
                        inner: Box::new(elem.clone()),
                    },
                    _ => elem.clone(),
                };
                match method {
                    "filter" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::filter", name),
                            span,
                        );
                        let pred_ty = Type::FnPtr {
                            params: vec![yielded],
                            ret: Box::new(Type::Bool),
                            effects: Vec::new(),
                            is_unsafe: false,
                            is_extern: false,
                        };
                        for a in args {
                            self.check_expr(a, Some(&pred_ty));
                        }
                        return base_ty;
                    }
                    "map" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::map", name),
                            span,
                        );
                        let fn_hint = Type::FnPtr {
                            params: vec![yielded],
                            ret: Box::new(elem.clone()),
                            effects: Vec::new(),
                            is_unsafe: false,
                            is_extern: false,
                        };
                        let mapped_elem = args
                            .first()
                            .map(|a| match self.check_expr(a, Some(&fn_hint)) {
                                Type::FnPtr { ret, .. } | Type::Closure { ret, .. } => *ret,
                                other => other,
                            })
                            .unwrap_or(elem);
                        return Type::Generic {
                            name: "IntoIter".to_string(),
                            args: vec![mapped_elem],
                        };
                    }
                    "fold" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::fold", name),
                            span,
                        );
                        let acc_ty = args
                            .first()
                            .map(|a| self.check_expr(a, expected))
                            .unwrap_or(Type::I64);
                        if let Some(farg) = args.get(1) {
                            let f_hint = Type::FnPtr {
                                params: vec![acc_ty.clone(), yielded],
                                ret: Box::new(acc_ty.clone()),
                                effects: Vec::new(),
                                is_unsafe: false,
                                is_extern: false,
                            };
                            self.check_expr(farg, Some(&f_hint));
                        }
                        return acc_ty;
                    }
                    "any" | "all" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::{}", name, method),
                            span,
                        );
                        let pred_ty = Type::FnPtr {
                            params: vec![yielded],
                            ret: Box::new(Type::Bool),
                            effects: Vec::new(),
                            is_unsafe: false,
                            is_extern: false,
                        };
                        for a in args {
                            self.check_expr(a, Some(&pred_ty));
                        }
                        return Type::Bool;
                    }
                    "find" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::find", name),
                            span,
                        );
                        let pred_ty = Type::FnPtr {
                            params: vec![yielded.clone()],
                            ret: Box::new(Type::Bool),
                            effects: Vec::new(),
                            is_unsafe: false,
                            is_extern: false,
                        };
                        for a in args {
                            self.check_expr(a, Some(&pred_ty));
                        }
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![yielded],
                        };
                    }
                    "sum" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::sum", name),
                            span,
                        );
                        return expected.cloned().unwrap_or(elem);
                    }
                    "count" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::count", name),
                            span,
                        );
                        return Type::I64;
                    }
                    "collect" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            &format!("{}::collect", name),
                            span,
                        );
                        return Type::Generic {
                            name: "Vec".to_string(),
                            args: vec![elem],
                        };
                    }
                    "next" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::MutRef,
                            &format!("{}::next", name),
                            span,
                        );
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![yielded],
                        };
                    }
                    _ => {}
                }
            }
            Type::Generic { name, args: gargs } if name == "Option" => {
                let inner = gargs.first().cloned().unwrap_or(Type::I64);
                match method {
                    "is_some" | "is_none" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            &format!("Option::{}", method),
                            span,
                        );
                        return Type::Bool;
                    }
                    "unwrap" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            "Option::unwrap",
                            span,
                        );
                        return inner;
                    }
                    "unwrap_or" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::Move,
                            "Option::unwrap_or",
                            span,
                        );
                        for a in args {
                            self.check_expr(a, Some(&inner));
                        }
                        return inner;
                    }
                    "cloned" => {
                        self.record_and_validate_method_receiver(
                            expr_id,
                            &recv_ty,
                            ReceiverMode::SharedRef,
                            "Option::cloned",
                            span,
                        );
                        let unref = match inner {
                            Type::Ref { inner: i, .. } => *i,
                            other => other,
                        };
                        return Type::Generic {
                            name: "Option".to_string(),
                            args: vec![unref],
                        };
                    }
                    _ => {}
                }
            }
            _ => {}
        }

        // Common methods on any type (clone, len, is_empty, to_string)
        match method {
            "clone" => {
                self.record_and_validate_method_receiver(
                    expr_id,
                    &recv_ty,
                    ReceiverMode::SharedRef,
                    "clone",
                    span,
                );
                return base_ty;
            }
            "len" => {
                self.record_and_validate_method_receiver(
                    expr_id,
                    &recv_ty,
                    ReceiverMode::SharedRef,
                    "len",
                    span,
                );
                return Type::U64;
            }
            "is_empty" => {
                self.record_and_validate_method_receiver(
                    expr_id,
                    &recv_ty,
                    ReceiverMode::SharedRef,
                    "is_empty",
                    span,
                );
                return Type::Bool;
            }
            "to_string" => {
                self.record_and_validate_method_receiver(
                    expr_id,
                    &recv_ty,
                    ReceiverMode::SharedRef,
                    "to_string",
                    span,
                );
                return Type::Str;
            }
            _ => {}
        }

        for a in args {
            self.check_expr(a, None);
        }
        self.errors.push(Diagnostic::error(
            "E0227",
            format!("no method named `{}` found for type `{}`", method, base_ty),
            span,
        ));
        Type::Error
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
}

fn collect_pattern_binding_names(pat: &Pattern, bound: &mut std::collections::HashSet<String>) {
    match &pat.kind {
        PatternKind::Wildcard
        | PatternKind::IntLit(_)
        | PatternKind::FloatLit(_)
        | PatternKind::CharLit(_)
        | PatternKind::StringLit(_)
        | PatternKind::BoolLit(_)
        | PatternKind::Range { .. }
        | PatternKind::Path(_) => {}
        PatternKind::Binding { name, .. } => {
            bound.insert(name.clone());
        }
        PatternKind::Or(pats) | PatternKind::Tuple(pats) | PatternKind::Slice(pats) => {
            for p in pats {
                collect_pattern_binding_names(p, bound);
            }
        }
        PatternKind::TupleVariant { fields, .. } => {
            for p in fields {
                collect_pattern_binding_names(p, bound);
            }
        }
        PatternKind::StructVariant { fields, .. } => {
            for (fname, opt_p) in fields {
                if let Some(p) = opt_p {
                    collect_pattern_binding_names(p, bound);
                } else {
                    bound.insert(fname.clone());
                }
            }
        }
    }
}

fn scope_contains_var(scopes: &[HashMap<String, Type>], name: &str) -> bool {
    scopes.iter().rev().any(|s| s.contains_key(name))
}

fn record_captured_var(
    name: &str,
    bound: &std::collections::HashSet<String>,
    outer_scopes: &[HashMap<String, Type>],
    out: &mut Vec<String>,
) {
    if !bound.contains(name)
        && scope_contains_var(outer_scopes, name)
        && !out.iter().any(|existing| existing == name)
    {
        out.push(name.to_string());
    }
}

fn collect_closure_captures_expr(
    expr: &Expr,
    bound: &mut std::collections::HashSet<String>,
    outer_scopes: &[HashMap<String, Type>],
    out: &mut Vec<String>,
) {
    match &expr.kind {
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Error => {}
        ExprKind::Ident(n) => record_captured_var(n, bound, outer_scopes, out),
        ExprKind::PathExpr(segs) => {
            if segs.len() == 1 {
                record_captured_var(&segs[0], bound, outer_scopes, out);
            }
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Move(inner)
        | ExprKind::MutArg(inner)
        | ExprKind::Deref(inner)
        | ExprKind::FieldAccess { base: inner, .. }
        | ExprKind::TupleIndex { base: inner, .. }
        | ExprKind::ArrayRepeat { value: inner, .. }
        | ExprKind::Cast { expr: inner, .. }
        | ExprKind::TryOp(inner)
        | ExprKind::Await(inner) => {
            collect_closure_captures_expr(inner, bound, outer_scopes, out);
        }
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | ExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => {
            collect_closure_captures_expr(lhs, bound, outer_scopes, out);
            collect_closure_captures_expr(rhs, bound, outer_scopes, out);
        }
        ExprKind::Call { callee, args, .. } => {
            record_captured_var(callee, bound, outer_scopes, out);
            for a in args {
                collect_closure_captures_expr(a, bound, outer_scopes, out);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_closure_captures_expr(callee, bound, outer_scopes, out);
            for a in args {
                collect_closure_captures_expr(a, bound, outer_scopes, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_closure_captures_expr(receiver, bound, outer_scopes, out);
            for a in args {
                collect_closure_captures_expr(a, bound, outer_scopes, out);
            }
        }
        ExprKind::PathCall { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. }
        | ExprKind::Tuple(args)
        | ExprKind::ArrayLit(args)
        | ExprKind::StringInterp { exprs: args, .. } => {
            for a in args {
                collect_closure_captures_expr(a, bound, outer_scopes, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_closure_captures_expr(v, bound, outer_scopes, out);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => {}
            EnumVariantInit::Tuple(es) => {
                for e in es {
                    collect_closure_captures_expr(e, bound, outer_scopes, out);
                }
            }
            EnumVariantInit::Struct(fs) => {
                for (_, e) in fs {
                    collect_closure_captures_expr(e, bound, outer_scopes, out);
                }
            }
        },
        ExprKind::Closure { params, body } => {
            let mut inner_bound = bound.clone();
            for (p, _) in params {
                inner_bound.insert(p.clone());
            }
            collect_closure_captures_expr(body, &mut inner_bound, outer_scopes, out);
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_closure_captures_expr(scrutinee, bound, outer_scopes, out);
            for arm in arms {
                let mut arm_bound = bound.clone();
                collect_pattern_binding_names(&arm.pat, &mut arm_bound);
                if let Some(g) = &arm.guard {
                    collect_closure_captures_expr(g, &mut arm_bound, outer_scopes, out);
                }
                collect_closure_captures_expr(&arm.body, &mut arm_bound, outer_scopes, out);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_closure_captures_expr(cond, bound, outer_scopes, out);
            collect_closure_captures_block(then_block, bound, outer_scopes, out);
            if let Some(eb) = else_branch {
                collect_closure_captures_expr(eb, bound, outer_scopes, out);
            }
        }
        ExprKind::LoopExpr(b) | ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
            collect_closure_captures_block(b, bound, outer_scopes, out);
        }
        ExprKind::TryCatch {
            try_block,
            catch_pat,
            catch_block,
        } => {
            collect_closure_captures_block(try_block, bound, outer_scopes, out);
            let mut catch_bound = bound.clone();
            collect_pattern_binding_names(catch_pat, &mut catch_bound);
            collect_closure_captures_block(catch_block, &catch_bound, outer_scopes, out);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, ex) in bindings {
                collect_closure_captures_expr(ex, bound, outer_scopes, out);
            }
            collect_closure_captures_block(body, bound, outer_scopes, out);
        }
    }
}

fn collect_closure_captures_block(
    block: &Block,
    bound: &std::collections::HashSet<String>,
    outer_scopes: &[HashMap<String, Type>],
    out: &mut Vec<String>,
) {
    let mut inner_bound = bound.clone();
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let { name, init, .. } => {
                collect_closure_captures_expr(init, &mut inner_bound, outer_scopes, out);
                inner_bound.insert(name.clone());
            }
            StmtKind::LetPat { pat, init, .. } => {
                collect_closure_captures_expr(init, &mut inner_bound, outer_scopes, out);
                collect_pattern_binding_names(pat, &mut inner_bound);
            }
            StmtKind::Assign { target, value } => {
                collect_closure_captures_expr(target, &mut inner_bound, outer_scopes, out);
                collect_closure_captures_expr(value, &mut inner_bound, outer_scopes, out);
            }
            StmtKind::Expr(e) => {
                collect_closure_captures_expr(e, &mut inner_bound, outer_scopes, out);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_closure_captures_expr(cond, &mut inner_bound, outer_scopes, out);
                collect_closure_captures_block(then_block, &inner_bound, outer_scopes, out);
                if let Some(eb) = else_block {
                    collect_closure_captures_block(eb, &inner_bound, outer_scopes, out);
                }
            }
            StmtKind::While { cond, body } => {
                collect_closure_captures_expr(cond, &mut inner_bound, outer_scopes, out);
                collect_closure_captures_block(body, &inner_bound, outer_scopes, out);
            }
            StmtKind::For { pat, iter, body } => {
                collect_closure_captures_expr(iter, &mut inner_bound, outer_scopes, out);
                let mut loop_bound = inner_bound.clone();
                collect_pattern_binding_names(pat, &mut loop_bound);
                collect_closure_captures_block(body, &loop_bound, outer_scopes, out);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                collect_closure_captures_block(body, &inner_bound, outer_scopes, out);
            }
            StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => {
                collect_closure_captures_expr(e, &mut inner_bound, outer_scopes, out);
            }
            StmtKind::Return(None)
            | StmtKind::BreakVal(None)
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Error => {}
        }
    }
    if let Some(tail) = &block.tail_expr {
        collect_closure_captures_expr(tail, &mut inner_bound, outer_scopes, out);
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
                ExprKind::UnsafeBlock(b) | ExprKind::BlockExpr(b) | ExprKind::Provide { body: b, .. } => {
                    if block_always_returns(b) {
                        return true;
                    }
                }
                ExprKind::IfExpr {
                    then_block,
                    else_branch: Some(eb),
                    ..
                } => {
                    let else_returns = match &eb.kind {
                        ExprKind::BlockExpr(b) => block_always_returns(b),
                        _ => true,
                    };
                    if block_always_returns(then_block) && else_returns {
                        return true;
                    }
                }
                ExprKind::Match { arms, .. } if !arms.is_empty() => {
                    return true;
                }
                ExprKind::TryCatch { try_block, .. }
                    if block_always_returns(try_block) => {
                        return true;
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
            StmtKind::Scope { body } | StmtKind::Loop { body }
                if block_always_returns(body) => {
                    return true;
                }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod receiver_mutability_tests {
    use super::*;

    #[test]
    fn receiver_has_immutable_ref_handles_direct_and_nested_refs() {
        let counter = Type::Struct("Counter".into());
        assert!(!receiver_has_immutable_ref(&counter));
        assert!(!receiver_has_immutable_ref(&Type::Ref {
            mutable: true,
            inner: Box::new(counter.clone()),
        }));
        assert!(!receiver_has_immutable_ref(&Type::Box(Box::new(
            counter.clone()
        ))));
        assert!(receiver_has_immutable_ref(&Type::Ref {
            mutable: false,
            inner: Box::new(counter.clone()),
        }));
        // &&Counter
        assert!(receiver_has_immutable_ref(&Type::Ref {
            mutable: false,
            inner: Box::new(Type::Ref {
                mutable: false,
                inner: Box::new(counter.clone()),
            }),
        }));
        // &mut &Counter
        assert!(receiver_has_immutable_ref(&Type::Ref {
            mutable: true,
            inner: Box::new(Type::Ref {
                mutable: false,
                inner: Box::new(counter.clone()),
            }),
        }));
        // & &mut Counter
        assert!(receiver_has_immutable_ref(&Type::Ref {
            mutable: false,
            inner: Box::new(Type::Ref {
                mutable: true,
                inner: Box::new(counter.clone()),
            }),
        }));
        // Box<&Counter>
        assert!(receiver_has_immutable_ref(&Type::Box(Box::new(
            Type::Ref {
                mutable: false,
                inner: Box::new(counter),
            }
        ))));
    }

    #[test]
    fn builtin_vec_and_map_methods_record_receiver_modes_and_reject_imm_ref() {
        let vec_i64 = Type::Generic {
            name: "Vec".into(),
            args: vec![Type::I64],
        };
        let imm_vec = Type::Ref {
            mutable: false,
            inner: Box::new(vec_i64.clone()),
        };
        let structs = HashMap::new();
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "test", false);
        checker.insert("v".into(), imm_vec);
        checker.insert("mv".into(), vec_i64);

        let recv_imm = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(1),
            kind: ExprKind::Ident("v".into()),
            span: Span::new(0, 1),
        };
        let arg = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(2),
            kind: ExprKind::IntLit(42),
            span: Span::new(2, 4),
        };
        checker.check_method_call(
            (ModuleId::ROOT, LocalExprId(3)),
            &recv_imm,
            "push",
            &[arg],
            None,
            false,
            Span::new(0, 10),
        );
        assert_eq!(
            checker
                .method_receiver_modes
                .get(&(ModuleId::ROOT, LocalExprId(3))),
            Some(&ReceiverMode::MutRef)
        );
        assert!(
            checker.errors.iter().any(|d| d.code == "E0304"),
            "expected E0304 for Vec::push on &Vec<i64>, got {:?}",
            checker.errors
        );

        let recv_mut = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(4),
            kind: ExprKind::Ident("mv".into()),
            span: Span::new(11, 13),
        };
        checker.errors.clear();
        checker.check_method_call(
            (ModuleId::ROOT, LocalExprId(5)),
            &recv_mut,
            "len",
            &[],
            None,
            false,
            Span::new(11, 19),
        );
        assert_eq!(
            checker
                .method_receiver_modes
                .get(&(ModuleId::ROOT, LocalExprId(5))),
            Some(&ReceiverMode::SharedRef)
        );
        assert!(checker.errors.is_empty());
    }

    #[test]
    fn enum_struct_variant_literal_emits_aligned_field_error_codes() {
        let structs = HashMap::new();
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        env.enums.insert(
            "Msg".into(),
            EnumInfo {
                name: "Msg".into(),
                generics: vec![],
                variants: vec![EnumVariantInfo {
                    name: "Move".into(),
                    tag: 0,
                    fields: vec![("x".into(), Type::I64), ("y".into(), Type::I64)],
                    tuple_fields: vec![],
                    struct_fields: vec![("x".into(), Type::I64), ("y".into(), Type::I64)],
                    is_struct: true,
                    is_tuple: false,
                }],
                span: Span::dummy(),
            },
        );
        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "test", false);
        checker.env = Some(&env);

        let expr = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(10),
            kind: ExprKind::StructLit {
                name: "Msg::Move".into(),
                type_args: vec![],
                fields: vec![
                    (
                        "x".into(),
                        Expr {
                            module_id: ModuleId::ROOT,
                            id: LocalExprId(11),
                            kind: ExprKind::BoolLit(true),
                            span: Span::new(0, 4),
                        },
                    ),
                    (
                        "x".into(),
                        Expr {
                            module_id: ModuleId::ROOT,
                            id: LocalExprId(12),
                            kind: ExprKind::IntLit(1),
                            span: Span::new(5, 6),
                        },
                    ),
                    (
                        "z".into(),
                        Expr {
                            module_id: ModuleId::ROOT,
                            id: LocalExprId(13),
                            kind: ExprKind::IntLit(2),
                            span: Span::new(7, 8),
                        },
                    ),
                ],
            },
            span: Span::new(0, 10),
        };

        let _ = checker.check_expr(&expr, None);
        let codes: Vec<&str> = checker.errors.iter().map(|d| d.code).collect();
        assert!(codes.contains(&"E0218"), "expected E0218 for field type mismatch, got {:?}", codes);
        assert!(codes.contains(&"E0219"), "expected E0219 for unknown field, got {:?}", codes);
        assert!(codes.contains(&"E0229"), "expected E0229 for duplicate field, got {:?}", codes);
        assert!(!codes.contains(&"E0220"), "must not emit E0220 for enum struct-variant literal, got {:?}", codes);
    }
}

#[cfg(test)]
mod callable_and_closure_tests {
    use super::*;
    use ichor_ast::{Block, Expr, ExprKind, LocalExprId, ModuleId, Stmt, StmtKind};

    #[test]
    fn local_fnptr_and_callexpr_both_enforce_fails_e0245() {
        let structs = HashMap::new();
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        let fails_enum_name = "__FailsResult_i64__MyErr".to_string();
        env.fails_result_enums.insert(
            fails_enum_name.clone(),
            (Type::I64, vec![Type::Struct("MyErr".into())]),
        );

        let fn_ty = Type::FnPtr {
            params: vec![],
            ret: Box::new(Type::Enum(fails_enum_name)),
            effects: vec![],
            is_unsafe: false,
            is_extern: false,
        };

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "test", false);
        checker.env = Some(&env);
        checker.insert("f".into(), fn_ty);

        // Unhandled local identifier call `f()` must emit E0245.
        checker.check_call("f", &[], &[], None, false, Span::new(0, 3));
        assert!(
            checker
                .errors
                .iter()
                .any(|d| d.code == "E0245" && d.message.contains("`f`") && d.message.contains("MyErr")),
            "expected E0245 for unhandled local FnPtr call, got {:?}",
            checker.errors
        );

        // Handled local identifier call `f()?` (`is_try_operand = true`) must not emit E0245.
        checker.errors.clear();
        checker.check_call("f", &[], &[], None, true, Span::new(4, 8));
        assert!(
            checker.errors.is_empty(),
            "expected no errors for handled local FnPtr call, got {:?}",
            checker.errors
        );

        // Unhandled CallExpr `(f)()` must also emit E0245.
        let call_expr = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(2),
            kind: ExprKind::CallExpr {
                callee: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(1),
                    kind: ExprKind::Ident("f".into()),
                    span: Span::new(10, 11),
                }),
                args: vec![],
            },
            span: Span::new(9, 14),
        };
        checker.check_expr(&call_expr, None);
        assert!(
            checker
                .errors
                .iter()
                .any(|d| d.code == "E0245" && d.message.contains("MyErr")),
            "expected E0245 for unhandled CallExpr FnPtr call, got {:?}",
            checker.errors
        );
    }

    #[test]
    fn closure_return_validation_emits_e0203_and_preserves_body_type() {
        let structs = HashMap::new();
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();

        let expected_fn = Type::FnPtr {
            params: vec![Type::I64],
            ret: Box::new(Type::I64),
            effects: vec![],
            is_unsafe: false,
            is_extern: false,
        };

        // 1. Mismatched expression body `|x| true` against `fn(i64) -> i64`
        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "test", false);
        let mismatched_closure = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(10),
            kind: ExprKind::Closure {
                params: vec![("x".into(), None)],
                body: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(11),
                    kind: ExprKind::BoolLit(true),
                    span: Span::new(4, 8),
                }),
            },
            span: Span::new(0, 8),
        };
        let ty = checker.check_expr(&mismatched_closure, Some(&expected_fn));
        assert!(
            checker.errors.iter().any(|d| d.code == "E0203"),
            "expected E0203 for mismatched closure return, got {:?}",
            checker.errors
        );
        match ty {
            Type::Closure { ret, .. } => assert_eq!(*ret, Type::Bool),
            other => panic!("expected Type::Closure, got {:?}", other),
        }

        // 2. Unit-returning block body `|x| { let y = x }` against `fn(i64) -> i64`
        checker.errors.clear();
        let unit_block_closure = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(20),
            kind: ExprKind::Closure {
                params: vec![("x".into(), None)],
                body: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(21),
                    kind: ExprKind::BlockExpr(Block {
                        stmts: vec![],
                        tail_expr: None,
                        span: Span::new(10, 12),
                    }),
                    span: Span::new(10, 12),
                }),
            },
            span: Span::new(6, 12),
        };
        let ty = checker.check_expr(&unit_block_closure, Some(&expected_fn));
        assert!(
            checker.errors.iter().any(|d| d.code == "E0203"),
            "expected E0203 for unit-returning closure block, got {:?}",
            checker.errors
        );
        match ty {
            Type::Closure { ret, .. } => assert_eq!(*ret, Type::Unit),
            other => panic!("expected Type::Closure, got {:?}", other),
        }

        // 3. Diverging body `|x| { return x }` against `fn(i64) -> i64` must be allowed
        checker.errors.clear();
        let diverging_closure = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(30),
            kind: ExprKind::Closure {
                params: vec![("x".into(), None)],
                body: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(31),
                    kind: ExprKind::BlockExpr(Block {
                        stmts: vec![Stmt {
                            kind: StmtKind::Return(Some(Expr {
                                module_id: ModuleId::ROOT,
                                id: LocalExprId(32),
                                kind: ExprKind::Ident("x".into()),
                                span: Span::new(20, 21),
                            })),
                            span: Span::new(13, 21),
                        }],
                        tail_expr: None,
                        span: Span::new(12, 22),
                    }),
                    span: Span::new(12, 22),
                }),
            },
            span: Span::new(8, 22),
        };
        let ty = checker.check_expr(&diverging_closure, Some(&expected_fn));
        assert!(
            checker.errors.is_empty(),
            "expected diverging closure body to pass, got {:?}",
            checker.errors
        );
        match ty {
            Type::Closure { ret, .. } => assert_eq!(*ret, Type::I64),
            other => panic!("expected Type::Closure, got {:?}", other),
        }

        // 4. Error body `|x| unknown_ident` must not emit cascading E0203
        checker.errors.clear();
        let err_closure = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(40),
            kind: ExprKind::Closure {
                params: vec![("x".into(), None)],
                body: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(41),
                    kind: ExprKind::Ident("unknown_ident".into()),
                    span: Span::new(30, 43),
                }),
            },
            span: Span::new(26, 43),
        };
        checker.check_expr(&err_closure, Some(&expected_fn));
        assert!(
            checker.errors.iter().any(|d| d.code == "E0211"),
            "expected E0211 for unknown identifier, got {:?}",
            checker.errors
        );
        assert!(
            !checker.errors.iter().any(|d| d.code == "E0203"),
            "must not emit cascading E0203 when closure body is Type::Error, got {:?}",
            checker.errors
        );
    }

    #[test]
    fn closure_param_fnptr_fails_emits_e0245_and_call_arg_closure_mismatch_emits_e0203_and_e0226() {
        let structs = HashMap::new();
        let mut functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        let fails_enum_name = "__FailsResult_i64__MyErr".to_string();
        env.fails_result_enums.insert(
            fails_enum_name.clone(),
            (Type::I64, vec![Type::Struct("MyErr".into())]),
        );

        let fallible_fn_ty = Type::FnPtr {
            params: vec![],
            ret: Box::new(Type::Enum(fails_enum_name)),
            effects: vec![],
            is_unsafe: false,
            is_extern: false,
        };
        let expected_runner_ty = Type::FnPtr {
            params: vec![fallible_fn_ty],
            ret: Box::new(Type::I64),
            effects: vec![],
            is_unsafe: false,
            is_extern: false,
        };

        // Closure parameter `cb` inferred as fallible FnPtr, invoked as `cb()` without `?`.
        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "test", false);
        checker.env = Some(&env);
        let closure_with_param = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(50),
            kind: ExprKind::Closure {
                params: vec![("cb".into(), None)],
                body: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(51),
                    kind: ExprKind::Call {
                        callee: "cb".into(),
                        type_args: vec![],
                        args: vec![],
                    },
                    span: Span::new(6, 10),
                }),
            },
            span: Span::new(0, 10),
        };
        checker.check_expr(&closure_with_param, Some(&expected_runner_ty));
        assert!(
            checker
                .errors
                .iter()
                .any(|d| d.code == "E0245" && d.message.contains("`cb`") && d.message.contains("MyErr")),
            "expected E0245 for unhandled closure-parameter FnPtr call, got {:?}",
            checker.errors
        );

        // Call-site `apply(|x| true)` where `apply(f: fn(i64) -> i64)` must emit both E0203 and E0226.
        functions.insert(
            "apply".into(),
            FnSig {
                name: "apply".into(),
                params: vec![(
                    "f".into(),
                    false,
                    Type::FnPtr {
                        params: vec![Type::I64],
                        ret: Box::new(Type::I64),
                        effects: vec![],
                        is_unsafe: false,
                        is_extern: false,
                    },
                )],
                return_type: Type::I64,
                is_async: false,
                is_unsafe: false,
                is_extern: false,
                extern_abi: None,
                fast_math: false,
                multiversion: None,
                span: Span::new(0, 1),
            },
        );
        let mut checker2 =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "test", false);
        let arg_closure = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(60),
            kind: ExprKind::Closure {
                params: vec![("x".into(), None)],
                body: Box::new(Expr {
                    module_id: ModuleId::ROOT,
                    id: LocalExprId(61),
                    kind: ExprKind::BoolLit(true),
                    span: Span::new(14, 18),
                }),
            },
            span: Span::new(10, 18),
        };
        checker2.check_call("apply", &[], &[arg_closure], None, false, Span::new(4, 19));
        assert!(
            checker2.errors.iter().any(|d| d.code == "E0203"),
            "expected E0203 for mismatched closure argument body, got {:?}",
            checker2.errors
        );
        assert!(
            checker2.errors.iter().any(|d| d.code == "E0226"),
            "expected caller-side E0226 for mismatched closure argument, got {:?}",
            checker2.errors
        );
    }
}

#[cfg(test)]
mod effect_safety_and_spawn_scoped_tests {
    use super::*;

    fn mk_sig(name: &str, is_unsafe: bool, params: Vec<(String, bool, Type)>, ret: Type) -> FnSig {
        FnSig {
            name: name.to_string(),
            is_unsafe,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params,
            return_type: ret,
            multiversion: None,
            fast_math: false,
            span: Span::new(10, 20),
        }
    }

    fn mk_handler_impl(
        env: &mut TypeEnv,
        handler_name: &str,
        effect_name: &str,
        op_name: &str,
        self_mutable: bool,
        needed_effects: Vec<String>,
        record_via_impl_method_needs: bool,
    ) {
        let mangled = format!("{}__{}__{}", handler_name, effect_name, op_name);
        let sig = mk_sig(
            &mangled,
            false,
            vec![(
                "self".to_string(),
                false,
                Type::Ref {
                    mutable: self_mutable,
                    inner: Box::new(Type::Struct(handler_name.to_string())),
                },
            )],
            Type::I64,
        );
        let mut methods = HashMap::new();
        methods.insert(
            op_name.to_string(),
            EffectImplMethod {
                mangled_name: mangled.clone(),
                sig,
                has_self: true,
                self_by_ref: true,
                self_mutable,
            },
        );
        env.effect_impls.insert(
            (handler_name.to_string(), effect_name.to_string()),
            EffectImplInfo {
                effect_type_args: HashMap::new(),
                methods,
            },
        );
        if !needed_effects.is_empty() {
            if record_via_impl_method_needs {
                env.impl_method_needs.insert(
                    (handler_name.to_string(), op_name.to_string()),
                    needed_effects,
                );
            } else {
                env.fn_needs.insert(mangled, needed_effects);
            }
        }
    }

    fn mk_concrete_binding(handler_name: &str, span: Span) -> ActiveEffectBinding {
        ActiveEffectBinding {
            effect_type_args: HashMap::new(),
            handler_type: Some(Type::Struct(handler_name.to_string())),
            handler_name: Some(handler_name.to_string()),
            handler_span: Some(span),
            from_needs: false,
        }
    }

    fn mk_empty_struct(name: &str) -> StructInfo {
        let mut field_spans = HashMap::new();
        field_spans.insert("v".to_string(), Span::new(0, 1));
        StructInfo {
            name: name.to_string(),
            fields: vec![("v".to_string(), Type::I64)],
            field_spans,
            attrs: StructAttrs::default(),
            span: Span::new(0, 1),
        }
    }

    #[test]
    fn rejects_unsafe_impl_for_safe_effect_op_e0501() {
        let mut env = TypeEnv::default();
        let mut ops = HashMap::new();
        ops.insert("read".to_string(), mk_sig("read", false, vec![], Type::I64));
        env.effects.insert(
            "Reader".to_string(),
            EffectInfo {
                name: "Reader".to_string(),
                generics: vec![],
                operations: ops,
                span: Span::new(0, 10),
            },
        );
        let impl_sig = mk_sig("RawReader__Reader__read", true, vec![], Type::I64);
        let method_span = Span::new(40, 60);
        let mut errors = Vec::new();
        validate_and_record_effect_impl(
            "RawReader",
            "Reader",
            &HashMap::new(),
            &[(
                "read".to_string(),
                "RawReader__Reader__read".to_string(),
                impl_sig,
                method_span,
            )],
            Span::new(30, 70),
            &mut env,
            &mut errors,
            true,
        );
        assert_eq!(errors.len(), 1, "expected 1 error, got {:?}", errors);
        assert_eq!(errors[0].code, "E0501");
        assert_eq!(errors[0].span, method_span);
        assert!(errors[0].message.contains("safe"));
    }

    #[test]
    fn enforces_contravariant_effect_impl_param_mutability_e0501() {
        let mut env = TypeEnv::default();
        let imm_ref = Type::Ref {
            mutable: false,
            inner: Box::new(Type::I64),
        };
        let mut_ref = Type::Ref {
            mutable: true,
            inner: Box::new(Type::I64),
        };
        let mut ops = HashMap::new();
        ops.insert(
            "inspect".to_string(),
            mk_sig(
                "inspect",
                false,
                vec![("x".to_string(), false, imm_ref.clone())],
                Type::Unit,
            ),
        );
        ops.insert(
            "update".to_string(),
            mk_sig(
                "update",
                false,
                vec![("x".to_string(), false, mut_ref.clone())],
                Type::Unit,
            ),
        );
        env.effects.insert(
            "RefEff".to_string(),
            EffectInfo {
                name: "RefEff".to_string(),
                generics: vec![],
                operations: ops,
                span: Span::new(0, 10),
            },
        );

        // Handler taking `&mut i64` for `&i64` op must be rejected with E0501,
        // while handler taking `&i64` for `&mut i64` op is accepted contravariantly.
        let bad_inspect_span = Span::new(40, 60);
        let good_update_span = Span::new(65, 85);
        let bad_inspect = mk_sig(
            "H__RefEff__inspect",
            false,
            vec![("x".to_string(), false, mut_ref)],
            Type::Unit,
        );
        let good_update = mk_sig(
            "H__RefEff__update",
            false,
            vec![("x".to_string(), false, imm_ref)],
            Type::Unit,
        );
        let mut errors = Vec::new();
        validate_and_record_effect_impl(
            "H",
            "RefEff",
            &HashMap::new(),
            &[
                (
                    "inspect".to_string(),
                    "H__RefEff__inspect".to_string(),
                    bad_inspect,
                    bad_inspect_span,
                ),
                (
                    "update".to_string(),
                    "H__RefEff__update".to_string(),
                    good_update,
                    good_update_span,
                ),
            ],
            Span::new(30, 90),
            &mut env,
            &mut errors,
            true,
        );
        assert_eq!(errors.len(), 1, "expected 1 error, got {:?}", errors);
        assert_eq!(errors[0].code, "E0501");
        assert_eq!(errors[0].span, bad_inspect_span);
        assert!(errors[0].message.contains("parameter type mismatch"));
        assert!(
            errors[0]
                .secondary_spans
                .iter()
                .any(|s| s.span == Span::new(10, 20)),
            "expected secondary span pointing to op declaration, got {:?}",
            errors[0].secondary_spans
        );
    }

    #[test]
    fn rejects_by_value_self_on_effect_impl_e0501() {
        let mut env = TypeEnv::default();
        let mut ops = HashMap::new();
        ops.insert(
            "consume".to_string(),
            mk_sig("consume", false, vec![], Type::I64),
        );
        env.effects.insert(
            "Consumer".to_string(),
            EffectInfo {
                name: "Consumer".to_string(),
                generics: vec![],
                operations: ops,
                span: Span::new(0, 10),
            },
        );
        let by_val_sig = mk_sig(
            "Handler__Consumer__consume",
            false,
            vec![("self".to_string(), false, Type::Struct("Handler".to_string()))],
            Type::I64,
        );
        let method_span = Span::new(40, 60);
        let mut errors = Vec::new();
        validate_and_record_effect_impl(
            "Handler",
            "Consumer",
            &HashMap::new(),
            &[(
                "consume".to_string(),
                "Handler__Consumer__consume".to_string(),
                by_val_sig,
                method_span,
            )],
            Span::new(30, 70),
            &mut env,
            &mut errors,
            true,
        );
        assert_eq!(errors.len(), 1, "expected 1 error, got {:?}", errors);
        assert_eq!(errors[0].code, "E0501");
        assert_eq!(errors[0].span, method_span);
        assert!(errors[0].message.contains("by value"));
        assert!(
            errors[0]
                .notes
                .iter()
                .any(|n| n.message.contains("&self") && n.message.contains("&mut self")),
            "expected note suggesting `&self` or `&mut self`, got {:?}",
            errors[0].notes
        );
    }

    #[test]
    fn rejects_async_sync_mismatch_in_effect_impl_e0501() {
        let mut env = TypeEnv::default();
        let mut ops = HashMap::new();
        let sync_op = mk_sig("sync_op", false, vec![], Type::I64);
        let mut async_op = mk_sig("async_op", false, vec![], Type::I64);
        async_op.is_async = true;
        async_op.span = Span::new(22, 35);
        ops.insert("sync_op".to_string(), sync_op);
        ops.insert("async_op".to_string(), async_op);
        env.effects.insert(
            "AsyncEff".to_string(),
            EffectInfo {
                name: "AsyncEff".to_string(),
                generics: vec![],
                operations: ops,
                span: Span::new(0, 40),
            },
        );

        // Mismatch both ways: async impl for sync op, and sync impl for async op.
        let mut async_for_sync = mk_sig("H__AsyncEff__sync_op", false, vec![], Type::I64);
        async_for_sync.is_async = true;
        let sync_for_async = mk_sig("H__AsyncEff__async_op", false, vec![], Type::I64);
        let mut errors = Vec::new();
        validate_and_record_effect_impl(
            "H",
            "AsyncEff",
            &HashMap::new(),
            &[
                (
                    "sync_op".to_string(),
                    "H__AsyncEff__sync_op".to_string(),
                    async_for_sync,
                    Span::new(50, 70),
                ),
                (
                    "async_op".to_string(),
                    "H__AsyncEff__async_op".to_string(),
                    sync_for_async,
                    Span::new(75, 95),
                ),
            ],
            Span::new(45, 100),
            &mut env,
            &mut errors,
            true,
        );
        assert_eq!(errors.len(), 2, "expected 2 errors, got {:?}", errors);
        assert!(errors.iter().all(|d| d.code == "E0501"));
        assert!(
            errors
                .iter()
                .any(|d| d.span == Span::new(50, 70)
                    && d.secondary_spans.iter().any(|s| s.span == Span::new(10, 20))),
            "expected async-for-sync E0501 with secondary span on sync_op, got {:?}",
            errors
        );
        assert!(
            errors
                .iter()
                .any(|d| d.span == Span::new(75, 95)
                    && d.secondary_spans.iter().any(|s| s.span == Span::new(22, 35))),
            "expected sync-for-async E0501 with secondary span on async_op, got {:?}",
            errors
        );

        // Matching sync and async ops must succeed cleanly.
        let ok_sync = mk_sig("OkH__AsyncEff__sync_op", false, vec![], Type::I64);
        let mut ok_async = mk_sig("OkH__AsyncEff__async_op", false, vec![], Type::I64);
        ok_async.is_async = true;
        let mut ok_errors = Vec::new();
        validate_and_record_effect_impl(
            "OkH",
            "AsyncEff",
            &HashMap::new(),
            &[
                (
                    "sync_op".to_string(),
                    "OkH__AsyncEff__sync_op".to_string(),
                    ok_sync,
                    Span::new(110, 120),
                ),
                (
                    "async_op".to_string(),
                    "OkH__AsyncEff__async_op".to_string(),
                    ok_async,
                    Span::new(125, 135),
                ),
            ],
            Span::new(105, 140),
            &mut env,
            &mut ok_errors,
            true,
        );
        assert!(
            ok_errors.is_empty(),
            "matching sync/async effect impl should succeed, got {:?}",
            ok_errors
        );
    }

    #[test]
    fn allows_safe_impl_for_unsafe_effect_op_and_requires_unsafe_at_call_site() {
        let mut env = TypeEnv::default();
        let mut ops = HashMap::new();
        ops.insert("poke".to_string(), mk_sig("poke", true, vec![], Type::I64));
        env.effects.insert(
            "LowLevel".to_string(),
            EffectInfo {
                name: "LowLevel".to_string(),
                generics: vec![],
                operations: ops,
                span: Span::new(0, 10),
            },
        );
        let impl_sig = mk_sig("SafeHandler__LowLevel__poke", false, vec![], Type::I64);
        let mut errors = Vec::new();
        validate_and_record_effect_impl(
            "SafeHandler",
            "LowLevel",
            &HashMap::new(),
            &[(
                "poke".to_string(),
                "SafeHandler__LowLevel__poke".to_string(),
                impl_sig,
                Span::new(40, 60),
            )],
            Span::new(30, 70),
            &mut env,
            &mut errors,
            true,
        );
        assert!(
            errors.is_empty(),
            "safe handler for unsafe op should be accepted, got {:?}",
            errors
        );

        let structs = HashMap::new();
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "caller", false);
        checker.env = Some(&env);
        checker.active_effects.insert(
            "LowLevel".to_string(),
            mk_concrete_binding("SafeHandler", Span::new(1, 2)),
        );
        let path = vec!["LowLevel".to_string(), "poke".to_string()];
        let _ = checker.check_path_call(&path, &[], None, false, Span::new(100, 115));
        assert!(
            checker.errors.iter().any(|d| d.code == "E0402"),
            "calling unsafe effect op outside unsafe block must emit E0402, got {:?}",
            checker.errors
        );
    }

    #[test]
    fn spawn_scoped_rejects_transitive_mut_handler_e0606() {
        let mut structs = HashMap::new();
        structs.insert("OuterH".to_string(), mk_empty_struct("OuterH"));
        structs.insert("InnerMutH".to_string(), mk_empty_struct("InnerMutH"));
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        mk_handler_impl(
            &mut env,
            "OuterH",
            "Outer",
            "run",
            false,
            vec!["Inner".to_string()],
            false,
        );
        mk_handler_impl(&mut env, "InnerMutH", "Inner", "inc", true, vec![], false);

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "main", false);
        checker.env = Some(&env);
        checker.active_effects.insert(
            "Outer".to_string(),
            mk_concrete_binding("OuterH", Span::new(1, 5)),
        );
        checker.active_effects.insert(
            "Inner".to_string(),
            mk_concrete_binding("InnerMutH", Span::new(6, 10)),
        );
        checker.check_spawn_scoped_effects("worker", &["Outer".to_string()], Span::new(20, 30));
        let e0606 = checker
            .errors
            .iter()
            .find(|d| d.code == "E0606")
            .unwrap_or_else(|| panic!("expected E0606, got {:?}", checker.errors));
        assert!(
            e0606.notes.iter().any(|n| n.message.contains("Outer -> Inner")),
            "expected transitive chain note `Outer -> Inner`, got {:?}",
            e0606.notes
        );
    }

    #[test]
    fn spawn_scoped_rejects_transitive_non_sync_handler_e0602() {
        let mut structs = HashMap::new();
        structs.insert("OuterH".to_string(), mk_empty_struct("OuterH"));
        structs.insert("NonSyncH".to_string(), mk_empty_struct("NonSyncH"));
        let functions = HashMap::new();
        let statics = HashMap::new();
        let mut trait_impls = HashMap::new();
        trait_impls.insert(
            ("NonSyncH".to_string(), MarkerTrait::Sync),
            TraitImplInfo {
                is_unsafe: false,
                is_negative: true,
                span: Span::new(1, 2),
            },
        );
        let mut env = TypeEnv::default();
        mk_handler_impl(
            &mut env,
            "OuterH",
            "Outer",
            "run",
            false,
            vec!["Inner".to_string()],
            true,
        );
        mk_handler_impl(&mut env, "NonSyncH", "Inner", "get", false, vec![], false);

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "main", false);
        checker.env = Some(&env);
        checker.active_effects.insert(
            "Outer".to_string(),
            mk_concrete_binding("OuterH", Span::new(1, 5)),
        );
        checker.active_effects.insert(
            "Inner".to_string(),
            mk_concrete_binding("NonSyncH", Span::new(6, 10)),
        );
        checker.check_spawn_scoped_effects("worker", &["Outer".to_string()], Span::new(20, 30));
        let e0602 = checker
            .errors
            .iter()
            .find(|d| d.code == "E0602")
            .unwrap_or_else(|| panic!("expected E0602, got {:?}", checker.errors));
        assert!(
            e0602.notes.iter().any(|n| n.message.contains("Outer -> Inner")),
            "expected transitive chain note `Outer -> Inner`, got {:?}",
            e0602.notes
        );
    }

    #[test]
    fn spawn_scoped_rejects_transitive_abstract_effect_e0602() {
        let mut structs = HashMap::new();
        structs.insert("OuterH".to_string(), mk_empty_struct("OuterH"));
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        mk_handler_impl(
            &mut env,
            "OuterH",
            "Outer",
            "run",
            false,
            vec!["Inner".to_string()],
            false,
        );

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "main", false);
        checker.env = Some(&env);
        checker.active_effects.insert(
            "Outer".to_string(),
            mk_concrete_binding("OuterH", Span::new(1, 5)),
        );
        checker
            .active_effects
            .insert("Inner".to_string(), ActiveEffectBinding::from_needs());
        checker.check_spawn_scoped_effects("worker", &["Outer".to_string()], Span::new(20, 30));
        let e0602 = checker
            .errors
            .iter()
            .find(|d| d.code == "E0602")
            .unwrap_or_else(|| panic!("expected E0602, got {:?}", checker.errors));
        assert!(
            e0602.notes.iter().any(|n| n.message.contains("Outer -> Inner")),
            "expected transitive chain note `Outer -> Inner`, got {:?}",
            e0602.notes
        );
    }

    #[test]
    fn spawn_scoped_rejects_three_hop_forwarding_chain_to_mut_handler_e0606() {
        let mut structs = HashMap::new();
        for name in ["H1", "H2", "H3", "HLeaf"] {
            structs.insert(name.to_string(), mk_empty_struct(name));
        }
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        mk_handler_impl(&mut env, "H1", "Hop1", "f", false, vec!["Hop2".to_string()], false);
        mk_handler_impl(&mut env, "H2", "Hop2", "f", false, vec!["Hop3".to_string()], true);
        mk_handler_impl(&mut env, "H3", "Hop3", "f", false, vec!["Leaf".to_string()], false);
        mk_handler_impl(&mut env, "HLeaf", "Leaf", "mutate", true, vec![], false);

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "main", false);
        checker.env = Some(&env);
        checker
            .active_effects
            .insert("Hop1".to_string(), mk_concrete_binding("H1", Span::new(1, 2)));
        checker
            .active_effects
            .insert("Hop2".to_string(), mk_concrete_binding("H2", Span::new(3, 4)));
        checker
            .active_effects
            .insert("Hop3".to_string(), mk_concrete_binding("H3", Span::new(5, 6)));
        checker.active_effects.insert(
            "Leaf".to_string(),
            mk_concrete_binding("HLeaf", Span::new(7, 8)),
        );
        checker.check_spawn_scoped_effects("worker", &["Hop1".to_string()], Span::new(20, 30));
        let e0606 = checker
            .errors
            .iter()
            .find(|d| d.code == "E0606")
            .unwrap_or_else(|| panic!("expected E0606, got {:?}", checker.errors));
        assert!(
            e0606
                .notes
                .iter()
                .any(|n| n.message.contains("Hop1 -> Hop2 -> Hop3 -> Leaf")),
            "expected full 3-hop chain note, got {:?}",
            e0606.notes
        );
    }

    #[test]
    fn spawn_scoped_terminates_cleanly_on_cyclic_handler_needs() {
        let mut structs = HashMap::new();
        structs.insert("HA".to_string(), mk_empty_struct("HA"));
        structs.insert("HB".to_string(), mk_empty_struct("HB"));
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();
        let mut env = TypeEnv::default();
        mk_handler_impl(
            &mut env,
            "HA",
            "CycleA",
            "step",
            false,
            vec!["CycleB".to_string()],
            false,
        );
        mk_handler_impl(
            &mut env,
            "HB",
            "CycleB",
            "step",
            false,
            vec!["CycleA".to_string()],
            false,
        );

        let mut checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "main", false);
        checker.env = Some(&env);
        checker.active_effects.insert(
            "CycleA".to_string(),
            mk_concrete_binding("HA", Span::new(1, 2)),
        );
        checker.active_effects.insert(
            "CycleB".to_string(),
            mk_concrete_binding("HB", Span::new(3, 4)),
        );
        checker.check_spawn_scoped_effects("worker", &["CycleA".to_string()], Span::new(20, 30));
        assert!(
            checker.errors.is_empty(),
            "valid cyclic Sync &self handlers should terminate cleanly with no errors, got {:?}",
            checker.errors
        );
    }

    #[test]
    fn unsafe_builtin_guard_rejects_safe_and_allows_unsafe_context() {
        let structs = HashMap::new();
        let functions = HashMap::new();
        let statics = HashMap::new();
        let trait_impls = HashMap::new();

        let unsafe_builtins = [
            "str_from_raw",
            "mem_alloc",
            "mem_realloc",
            "mem_dealloc",
            "mem_read_i64",
            "mem_write_i64",
            "mem_read_u64",
            "mem_write_u64",
            "mem_read_u8",
            "mem_write_u8",
            "mem_copy_bytes",
            "mem_zero_bytes",
            "mem_read",
            "mem_write",
            "mem_ref",
            "mem_ref_mut",
            "mem_slice",
            "mem_slice_mut",
            "sync_mutex_get",
            "sync_rwlock_get",
            "sync_mutex_set",
            "sync_rwlock_set",
        ];

        for name in unsafe_builtins {
            assert!(is_unsafe_builtin(name), "`{}` must be classified as unsafe", name);

            let mut safe_checker =
                FnChecker::new(&structs, &functions, &statics, &trait_impls, "safe_fn", false);
            safe_checker.check_unsafe_builtin(name, Span::new(1, 5));
            assert!(
                safe_checker.errors.iter().any(|d| d.code == "E0402" && d.message.contains(name)),
                "safe call to `{}` must emit E0402, got {:?}",
                name,
                safe_checker.errors
            );

            let mut unsafe_checker =
                FnChecker::new(&structs, &functions, &statics, &trait_impls, "unsafe_fn", true);
            unsafe_checker.check_unsafe_builtin(name, Span::new(1, 5));
            assert!(
                unsafe_checker.errors.is_empty(),
                "unsafe call to `{}` must not emit E0402, got {:?}",
                name,
                unsafe_checker.errors
            );
        }
    }

    #[test]
    fn qualified_and_unqualified_static_mut_paths_emit_e0404_when_safe() {
        let structs = HashMap::new();
        let functions = HashMap::new();
        let mut statics = HashMap::new();
        statics.insert(
            "COUNTER".to_string(),
            StaticInfo {
                name: "COUNTER".to_string(),
                mutable: true,
                is_const: false,
                ty: Type::I64,
                init_value: None,
                span: Span::new(0, 10),
            },
        );
        let trait_impls = HashMap::new();

        let multi_path = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(1),
            kind: ExprKind::PathExpr(vec!["state".to_string(), "COUNTER".to_string()]),
            span: Span::new(20, 34),
        };
        let single_path = Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(2),
            kind: ExprKind::PathExpr(vec!["COUNTER".to_string()]),
            span: Span::new(40, 47),
        };

        let mut safe_checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "safe_fn", false);
        assert_eq!(safe_checker.check_expr(&multi_path, None), Type::I64);
        assert_eq!(safe_checker.check_expr(&single_path, None), Type::I64);
        let e0404_count = safe_checker
            .errors
            .iter()
            .filter(|d| d.code == "E0404" && d.message.contains("COUNTER"))
            .count();
        assert_eq!(
            e0404_count, 2,
            "expected E0404 for both multi-segment and single-segment PathExpr, got {:?}",
            safe_checker.errors
        );

        let mut unsafe_checker =
            FnChecker::new(&structs, &functions, &statics, &trait_impls, "unsafe_fn", true);
        assert_eq!(unsafe_checker.check_expr(&multi_path, None), Type::I64);
        assert_eq!(unsafe_checker.check_expr(&single_path, None), Type::I64);
        assert!(
            unsafe_checker.errors.is_empty(),
            "unsafe context must allow qualified static mut access, got {:?}",
            unsafe_checker.errors
        );
    }
}

