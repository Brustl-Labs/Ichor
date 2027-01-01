use std::collections::{HashMap, HashSet};

use ichor_ast::*;
use ichor_span::{Diagnostic, Span};

/// Mangles a generic type instantiation like `Option<i64>` into `Option__i64`.
pub fn mangle_type_expr(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Named(n) => n.clone(),
        TypeExprKind::Generic { name, args } => {
            let mut s = name.clone();
            for a in args {
                s.push_str("__");
                match a {
                    TypeArg::Type(t) => s.push_str(&mangle_type_expr(t)),
                    TypeArg::ConstInt(n) => s.push_str(&n.to_string()),
                }
            }
            s
        }
        TypeExprKind::Path(segs) => segs.join("__"),
        TypeExprKind::Tuple(elems) => {
            let mut s = "tup".to_string();
            for e in elems {
                s.push('_');
                s.push_str(&mangle_type_expr(e));
            }
            s
        }
        TypeExprKind::Slice(inner) => format!("slice_{}", mangle_type_expr(inner)),
        TypeExprKind::Unit => "unit".to_string(),
        TypeExprKind::Ref { mutable: false, inner } => format!("ref_{}", mangle_type_expr(inner)),
        TypeExprKind::Ref { mutable: true, inner } => format!("mutref_{}", mangle_type_expr(inner)),
        TypeExprKind::RawPtr { mutable: false, inner } => {
            format!("ptr_{}", mangle_type_expr(inner))
        }
        TypeExprKind::RawPtr { mutable: true, inner } => {
            format!("mutptr_{}", mangle_type_expr(inner))
        }
        TypeExprKind::Box(inner) => format!("Box_{}", mangle_type_expr(inner)),
        TypeExprKind::Array { elem, len } => format!("arr_{}_{}", mangle_type_expr(elem), len),
        TypeExprKind::Simd { elem, lanes } => format!("simd_{}_{}", mangle_type_expr(elem), lanes),
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => {
            let mut s = if *is_unsafe {
                "unsafe_fn".to_string()
            } else {
                "fn".to_string()
            };
            for p in params {
                s.push('_');
                s.push_str(&mangle_type_expr(p));
            }
            s.push_str("_to_");
            if let Some(r) = ret {
                s.push_str(&mangle_type_expr(r));
            } else {
                s.push_str("unit");
            }
            s
        }
        TypeExprKind::Error => "err".to_string(),
    }
}

fn is_builtin_collection_name(name: &str) -> bool {
    matches!(
        name,
        "Vec" | "Map" | "Set" | "Iter" | "IterMut" | "IntoIter"
    )
}

fn collect_user_types<'a>(items: &'a [Item], out: &mut HashSet<&'a str>) {
    for item in items {
        match item {
            Item::Struct(s) => {
                out.insert(s.name.as_str());
            }
            Item::Enum(e) => {
                out.insert(e.name.as_str());
            }
            Item::Mod(m) => {
                if let Some(ref sub) = m.items {
                    collect_user_types(sub, out);
                }
            }
            _ => {}
        }
    }
}

/// Returns `true` if `program` contains any high-level constructs that require lowering
/// (enums, traits, impls, inline mods, generics, closures, path calls, method calls, match, try, if/block exprs).
pub fn program_needs_lowering(program: &Program) -> bool {
    let mut user_types: HashSet<&str> = HashSet::new();
    collect_user_types(&program.items, &mut user_types);
    for item in &program.items {
        match item {
            Item::Enum(_) | Item::Trait(_) | Item::Impl(_) | Item::Mod(_) => return true,
            Item::Struct(s) if !s.generics.is_empty() => return true,
            Item::Struct(s) => {
                if s.fields
                    .iter()
                    .any(|f| type_expr_needs_lowering(&f.ty, &user_types))
                {
                    return true;
                }
                if let StructKind::Tuple(ref tys) = s.kind {
                    if tys.iter().any(|t| type_expr_needs_lowering(t, &user_types)) {
                        return true;
                    }
                }
            }
            Item::Function(f) => {
                if !f.generics.is_empty() || block_needs_lowering(&f.body, &user_types) {
                    return true;
                }
                if f.params
                    .iter()
                    .any(|p| type_expr_needs_lowering(&p.ty, &user_types))
                {
                    return true;
                }
                if f.return_type
                    .as_ref()
                    .is_some_and(|t| type_expr_needs_lowering(t, &user_types))
                {
                    return true;
                }
                if f.fails
                    .iter()
                    .any(|t| type_expr_needs_lowering(t, &user_types))
                {
                    return true;
                }
            }
            Item::Effect(ef) => {
                for op in &ef.operations {
                    if op
                        .params
                        .iter()
                        .any(|p| type_expr_needs_lowering(&p.ty, &user_types))
                        || op
                            .return_type
                            .as_ref()
                            .is_some_and(|t| type_expr_needs_lowering(t, &user_types))
                        || op
                            .fails
                            .iter()
                            .any(|t| type_expr_needs_lowering(t, &user_types))
                    {
                        return true;
                    }
                }
            }
            Item::TypeAlias(ta) => {
                if !ta.generics.is_empty() || type_expr_needs_lowering(&ta.ty, &user_types) {
                    return true;
                }
            }
            Item::Static(st) => {
                if type_expr_needs_lowering(&st.ty, &user_types)
                    || expr_needs_lowering(&st.init, &user_types)
                {
                    return true;
                }
            }
            Item::Const(c)
                if (type_expr_needs_lowering(&c.ty, &user_types)
                    || expr_needs_lowering(&c.init, &user_types))
                => {
                    return true;
                }
            _ => {}
        }
    }
    false
}

fn type_expr_needs_lowering(ty: &TypeExpr, user_types: &HashSet<&str>) -> bool {
    match &ty.kind {
        TypeExprKind::Generic { name, args } => {
            if is_builtin_collection_name(name) && !user_types.contains(name.as_str()) {
                args.iter().any(|a| match a {
                    TypeArg::Type(t) => type_expr_needs_lowering(t, user_types),
                    TypeArg::ConstInt(_) => false,
                })
            } else {
                true
            }
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner)
        | TypeExprKind::Slice(inner) => type_expr_needs_lowering(inner, user_types),
        TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
            type_expr_needs_lowering(elem, user_types)
        }
        TypeExprKind::Tuple(elems) => elems
            .iter()
            .any(|e| type_expr_needs_lowering(e, user_types)),
        TypeExprKind::FnPtr { params, ret, .. } => {
            params
                .iter()
                .any(|p| type_expr_needs_lowering(p, user_types))
                || ret
                    .as_ref()
                    .is_some_and(|r| type_expr_needs_lowering(r, user_types))
        }
        _ => false,
    }
}

fn block_needs_lowering(b: &Block, user_types: &HashSet<&str>) -> bool {
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Let { ty, init, .. } | StmtKind::LetPat { ty, init, .. } => {
                if ty
                    .as_ref()
                    .is_some_and(|t| type_expr_needs_lowering(t, user_types))
                    || expr_needs_lowering(init, user_types)
                {
                    return true;
                }
            }
            StmtKind::Assign { target, value } => {
                if expr_needs_lowering(target, user_types)
                    || expr_needs_lowering(value, user_types)
                {
                    return true;
                }
            }
            StmtKind::Expr(e) => {
                if expr_needs_lowering(e, user_types) {
                    return true;
                }
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                if expr_needs_lowering(cond, user_types)
                    || block_needs_lowering(then_block, user_types)
                    || else_block
                        .as_ref()
                        .is_some_and(|eb| block_needs_lowering(eb, user_types))
                {
                    return true;
                }
            }
            StmtKind::While { cond, body } => {
                if expr_needs_lowering(cond, user_types) || block_needs_lowering(body, user_types) {
                    return true;
                }
            }
            StmtKind::For { iter, body, .. } => {
                if expr_needs_lowering(iter, user_types) || block_needs_lowering(body, user_types) {
                    return true;
                }
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                if block_needs_lowering(body, user_types) {
                    return true;
                }
            }
            StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
                if opt
                    .as_ref()
                    .is_some_and(|e| expr_needs_lowering(e, user_types))
                {
                    return true;
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }
    b.tail_expr
        .as_ref()
        .is_some_and(|e| expr_needs_lowering(e, user_types))
}

fn expr_needs_lowering(e: &Expr, user_types: &HashSet<&str>) -> bool {
    match &e.kind {
        ExprKind::Closure { .. }
        | ExprKind::PathCall { .. }
        | ExprKind::MethodCall { .. }
        | ExprKind::EnumVariant { .. }
        | ExprKind::Match { .. }
        | ExprKind::TryOp(_)
        | ExprKind::CallExpr { .. }
        | ExprKind::BlockExpr(_)
        | ExprKind::IfExpr { .. }
        | ExprKind::Provide { .. } => true,
        ExprKind::Call {
            type_args, args, ..
        } => {
            !type_args.is_empty()
                || args.iter().any(|a| expr_needs_lowering(a, user_types))
        }
        ExprKind::StructLit {
            type_args, fields, ..
        } => {
            !type_args.is_empty()
                || fields
                    .iter()
                    .any(|(_, v)| expr_needs_lowering(v, user_types))
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Borrow { expr, .. }
        | ExprKind::Move(expr)
        | ExprKind::MutArg(expr)
        | ExprKind::Deref(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::TupleIndex { base: expr, .. }
        | ExprKind::Await(expr) => expr_needs_lowering(expr, user_types),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | ExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => expr_needs_lowering(lhs, user_types) || expr_needs_lowering(rhs, user_types),
        ExprKind::ArrayLit(es) | ExprKind::Tuple(es) => {
            es.iter().any(|x| expr_needs_lowering(x, user_types))
        }
        ExprKind::StringInterp { exprs, .. } => {
            exprs.iter().any(|x| expr_needs_lowering(x, user_types))
        }
        ExprKind::ArrayRepeat { value, .. } => expr_needs_lowering(value, user_types),
        ExprKind::Cast { expr, ty } => {
            expr_needs_lowering(expr, user_types) || type_expr_needs_lowering(ty, user_types)
        }
        ExprKind::UnsafeBlock(b) | ExprKind::LoopExpr(b) => block_needs_lowering(b, user_types),
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => block_needs_lowering(try_block, user_types)
            || block_needs_lowering(catch_block, user_types),
        ExprKind::SimdAssociatedCall { ty, args, .. } => {
            type_expr_needs_lowering(ty, user_types)
                || args.iter().any(|a| expr_needs_lowering(a, user_types))
        }
        _ => false,
    }
}

/// Metadata recorded when `impl Effect for Handler` is lowered to mangled functions.
#[derive(Debug, Clone)]
pub struct LoweredEffectImpl {
    pub handler_type: String,
    pub effect_name: String,
    pub effect_type_args: Vec<TypeExpr>,
    /// `(op_name, mangled_fn_name, span)`
    pub methods: Vec<(String, String, Span)>,
    pub span: Span,
}

/// Lowers high-level constructs (inline mods, traits, impls, generics, closures, path calls)
/// into a concrete `Program` ready for `ichor-typeck`, `ichor-borrowck`, and `ichor-mir`.
pub fn lower_high_level_program(program: &Program) -> (Program, Vec<Diagnostic>) {
    let (lowered, _effect_impls, errors) = lower_high_level_program_with_meta(program);
    (lowered, errors)
}

/// Cross-module symbol and template environment used to lower a single dirty module
/// without re-parsing or merging green modules.
#[derive(Debug, Clone, Default)]
pub struct ExternalLoweringEnv {
    pub user_defined_types: HashSet<String>,
    pub traits: HashMap<String, TraitDef>,
    pub effects: HashMap<String, EffectDef>,
    pub type_aliases: HashMap<String, TypeAliasDef>,
    pub concrete_structs: HashMap<String, StructDef>,
    pub generic_structs: HashMap<String, StructDef>,
    pub generic_enums: HashMap<String, EnumDef>,
    pub generic_fns: HashMap<String, FnDef>,
    pub generic_impls: Vec<ImplDef>,
    pub implemented_traits: HashSet<(String, String)>,
    pub enum_variants: HashMap<String, HashSet<String>>,
    pub generic_enum_variants: HashMap<String, HashSet<String>>,
    pub enum_variant_payloads: HashMap<(String, String), Vec<TypeExpr>>,
    pub struct_field_defs: HashMap<String, Vec<(String, TypeExpr)>>,
    pub fn_ret_types: HashMap<String, TypeExpr>,
    pub fn_param_types: HashMap<String, Vec<TypeExpr>>,
}

/// Output of per-module high-level AST lowering.
#[derive(Debug, Clone)]
pub struct ModuleLoweringOutput {
    /// Lowered concrete items owned by this module (including flattened inline `mod` items,
    /// lowered concrete `impl` methods, and module-scoped lifted closures).
    pub module_program: Program,
    /// Monomorphized generic instantiations (structs, enums, functions, generic impl methods)
    /// synthesized while lowering this module, separated for deduplicated specialization caching.
    pub specializations: Vec<Item>,
    pub lowered_effect_impls: Vec<LoweredEffectImpl>,
    pub errors: Vec<Diagnostic>,
}

/// Same as `lower_high_level_program`, also returning lowered effect implementation metadata.
pub fn lower_high_level_program_with_meta(
    program: &Program,
) -> (Program, Vec<LoweredEffectImpl>, Vec<Diagnostic>) {
    let mut ctx = LowerCtx::default();
    let (lowered, errors) = ctx.run(program);
    (lowered, ctx.lowered_effect_impls, errors)
}

/// Lowers a single dirty module against a pre-built cross-module `ExternalLoweringEnv`,
/// separating module-owned items from monomorphized generic specializations.
pub fn lower_module_with_env(
    module_program: &Program,
    module_id: ModuleId,
    ext: &ExternalLoweringEnv,
) -> ModuleLoweringOutput {
    let mut ctx = LowerCtx {
        traits: ext.traits.clone(),
        effects: ext.effects.clone(),
        type_aliases: ext.type_aliases.clone(),
        user_defined_types: ext.user_defined_types.clone(),
        concrete_structs: ext.concrete_structs.clone(),
        generic_structs: ext.generic_structs.clone(),
        generic_enums: ext.generic_enums.clone(),
        generic_fns: ext.generic_fns.clone(),
        generic_impls: ext.generic_impls.clone(),
        implemented_traits: ext.implemented_traits.clone(),
        enum_variants: ext.enum_variants.clone(),
        generic_enum_variants: ext.generic_enum_variants.clone(),
        enum_variant_payloads: ext.enum_variant_payloads.clone(),
        struct_field_defs: ext.struct_field_defs.clone(),
        fn_ret_types: ext.fn_ret_types.clone(),
        fn_param_types: ext.fn_param_types.clone(),
        closure_module_prefix: format!("m{}_", module_id.0),
        ..LowerCtx::default()
    };
    let (lowered, errors) = ctx.run(module_program);
    let mut module_items = Vec::with_capacity(lowered.items.len());
    let mut specializations = Vec::new();
    for item in lowered.items {
        let is_spec = match &item {
            Item::Struct(s) => ctx.specialized_struct_names.contains(&s.name),
            Item::Enum(e) => ctx.specialized_enum_names.contains(&e.name),
            Item::Function(f) => ctx.specialized_fn_names.contains(&f.name),
            _ => false,
        };
        if is_spec {
            specializations.push(item);
        } else {
            module_items.push(item);
        }
    }
    ModuleLoweringOutput {
        module_program: Program {
            items: module_items,
        },
        specializations,
        lowered_effect_impls: ctx.lowered_effect_impls,
        errors,
    }
}

#[derive(Default)]
struct LowerCtx {
    errors: Vec<Diagnostic>,
    traits: HashMap<String, TraitDef>,
    effects: HashMap<String, EffectDef>,
    lowered_effect_impls: Vec<LoweredEffectImpl>,
    type_aliases: HashMap<String, TypeAliasDef>,
    user_defined_types: HashSet<String>,
    concrete_structs: HashMap<String, StructDef>,
    generic_structs: HashMap<String, StructDef>,
    generic_enums: HashMap<String, EnumDef>,
    generic_fns: HashMap<String, FnDef>,
    generic_impls: Vec<ImplDef>,
    /// Tracks `(target_type_name, trait_name)` pairs that have been implemented.
    implemented_traits: HashSet<(String, String)>,
    /// Known concrete enum names -> variant names.
    enum_variants: HashMap<String, HashSet<String>>,
    /// Known generic enum names -> variant names.
    generic_enum_variants: HashMap<String, HashSet<String>>,
    /// Known concrete enum `(enum_name, variant_name)` -> tuple payload types.
    enum_variant_payloads: HashMap<(String, String), Vec<TypeExpr>>,
    /// Known concrete struct `struct_name` -> `(field_name, field_type)` list.
    struct_field_defs: HashMap<String, Vec<(String, TypeExpr)>>,
    /// Known concrete/lowered function return types for lightweight type inference.
    fn_ret_types: HashMap<String, TypeExpr>,
    /// Known concrete/lowered function parameter types for closure expected-type inference.
    fn_param_types: HashMap<String, Vec<TypeExpr>>,
    /// Already monomorphized structs/enums/functions to avoid duplicates.
    mono_structs: HashSet<String>,
    mono_enums: HashSet<String>,
    mono_fns: HashSet<String>,
    /// Canonical names of items synthesized from generic templates (used to partition
    /// specializations from module-owned items in `lower_module_with_env`).
    specialized_struct_names: HashSet<String>,
    specialized_enum_names: HashSet<String>,
    specialized_fn_names: HashSet<String>,
    /// Optional module prefix for lifted closures (empty in whole-program mode).
    closure_module_prefix: String,
    /// Pending concrete items produced during lowering.
    out_items: Vec<Item>,
    next_closure_id: usize,
    next_for_id: usize,
    next_expr_id: u32,
}

impl LowerCtx {
    fn alloc_id(&mut self) -> LocalExprId {
        let id = LocalExprId(self.next_expr_id);
        self.next_expr_id += 1;
        id
    }

    fn is_builtin_collection(&self, name: &str) -> bool {
        is_builtin_collection_name(name) && !self.user_defined_types.contains(name)
    }

    fn expand_type_alias(&self, ty: &TypeExpr) -> TypeExpr {
        let mut visiting = HashSet::new();
        self.expand_type_alias_inner(ty, &mut visiting)
    }

    fn expand_type_alias_inner(&self, ty: &TypeExpr, visiting: &mut HashSet<String>) -> TypeExpr {
        match &ty.kind {
            TypeExprKind::Named(name) => {
                if let Some(ta) = self.type_aliases.get(name) {
                    if ta.generics.is_empty() && visiting.insert(name.clone()) {
                        let expanded = self.expand_type_alias_inner(&ta.ty, visiting);
                        visiting.remove(name);
                        return TypeExpr {
                            kind: expanded.kind,
                            span: ty.span,
                        };
                    }
                }
                ty.clone()
            }
            TypeExprKind::Generic { name, args } => {
                if let Some(ta) = self.type_aliases.get(name) {
                    if !ta.generics.is_empty() && visiting.insert(name.clone()) {
                        let mut subst = HashMap::new();
                        for (gp, arg) in ta.generics.iter().zip(args.iter()) {
                            if let TypeArg::Type(t) = arg {
                                subst.insert(gp.name().to_string(), t.clone());
                            }
                        }
                        let substituted = subst_type_expr(&ta.ty, &subst);
                        let expanded = self.expand_type_alias_inner(&substituted, visiting);
                        visiting.remove(name);
                        return TypeExpr {
                            kind: expanded.kind,
                            span: ty.span,
                        };
                    }
                }
                ty.clone()
            }
            _ => ty.clone(),
        }
    }

    fn type_references_generic_def(&self, ty: &TypeExpr) -> bool {
        match &ty.kind {
            TypeExprKind::Generic { name, args } => {
                self.generic_structs.contains_key(name)
                    || self.generic_enums.contains_key(name)
                    || args.iter().any(|a| match a {
                        TypeArg::Type(t) => self.type_references_generic_def(t),
                        TypeArg::ConstInt(_) => false,
                    })
            }
            TypeExprKind::Ref { inner, .. }
            | TypeExprKind::RawPtr { inner, .. }
            | TypeExprKind::Box(inner)
            | TypeExprKind::Slice(inner)
            | TypeExprKind::Array { elem: inner, .. }
            | TypeExprKind::Simd { elem: inner, .. } => self.type_references_generic_def(inner),
            TypeExprKind::Tuple(elems) => elems.iter().any(|e| self.type_references_generic_def(e)),
            TypeExprKind::FnPtr { params, ret, .. } => {
                params.iter().any(|p| self.type_references_generic_def(p))
                    || ret
                        .as_ref()
                        .is_some_and(|r| self.type_references_generic_def(r))
            }
            _ => false,
        }
    }

    fn run(&mut self, program: &Program) -> (Program, Vec<Diagnostic>) {
        // 0. Flatten inline `mod foo { ... }` items
        let mut flat_items = Vec::new();
        Self::flatten_items(&program.items, &mut flat_items);

        // Pre-pass: record all user-defined struct/enum names so builtin collections
        // are not mistakenly treated as builtins when shadowed by user declarations.
        for item in &flat_items {
            match item {
                Item::Struct(s) => {
                    self.user_defined_types.insert(s.name.clone());
                }
                Item::Enum(e) => {
                    self.user_defined_types.insert(e.name.clone());
                }
                _ => {}
            }
        }

        // 1. Collect traits, effects, type aliases, generic definitions, and concrete enum variant names
        let mut concrete_impls = Vec::new();
        let mut concrete_items = Vec::new();
        let mut generic_aliases = Vec::new();

        for item in flat_items {
            match item {
                Item::Trait(t) => {
                    self.traits.insert(t.name.clone(), t);
                }
                Item::Effect(ef) => {
                    self.effects.insert(ef.name.clone(), ef.clone());
                    concrete_items.push(Item::Effect(ef));
                }
                Item::TypeAlias(ta) => {
                    self.type_aliases.insert(ta.name.clone(), ta.clone());
                    if ta.generics.is_empty() {
                        concrete_items.push(Item::TypeAlias(ta));
                    } else {
                        generic_aliases.push(ta);
                    }
                }
                Item::Struct(s) if !s.generics.is_empty() => {
                    self.generic_structs.insert(s.name.clone(), s);
                }
                Item::Enum(e) if !e.generics.is_empty() => {
                    let vnames: HashSet<String> =
                        e.variants.iter().map(|v| v.name.clone()).collect();
                    self.generic_enum_variants.insert(e.name.clone(), vnames);
                    self.generic_enums.insert(e.name.clone(), e);
                }
                Item::Enum(e) => {
                    let vnames: HashSet<String> =
                        e.variants.iter().map(|v| v.name.clone()).collect();
                    for v in &e.variants {
                        if let VariantKind::Tuple(ref ts) = v.kind {
                            self.enum_variant_payloads
                                .insert((e.name.clone(), v.name.clone()), ts.clone());
                        }
                    }
                    self.enum_variants.insert(e.name.clone(), vnames);
                    self.mono_enums.insert(e.name.clone());
                    concrete_items.push(Item::Enum(e));
                }
                Item::Function(f) if !f.generics.is_empty() => {
                    self.generic_fns.insert(f.name.clone(), f);
                }
                Item::Function(f) => {
                    self.fn_param_types.insert(
                        f.name.clone(),
                        f.params.iter().map(|p| p.ty.clone()).collect(),
                    );
                    if let Some(ref rt) = f.return_type {
                        self.fn_ret_types.insert(f.name.clone(), rt.clone());
                    }
                    concrete_items.push(Item::Function(f));
                }
                Item::Impl(imp) => {
                    if !imp.generics.is_empty() {
                        if let Some(ref tr) = imp.trait_ref {
                            let tn = base_type_name(tr);
                            let base = base_type_name(&imp.target_type);
                            self.implemented_traits.insert((base, tn));
                        }
                        self.generic_impls.push(imp);
                    } else {
                        concrete_impls.push(imp);
                    }
                }
                Item::Struct(s) => {
                    self.mono_structs.insert(s.name.clone());
                    self.concrete_structs.insert(s.name.clone(), s.clone());
                    self.struct_field_defs.insert(
                        s.name.clone(),
                        s.fields
                            .iter()
                            .map(|f| (f.name.clone(), f.ty.clone()))
                            .collect(),
                    );
                    concrete_items.push(Item::Struct(s));
                }
                Item::Mod(_) => {}
                other => concrete_items.push(other),
            }
        }

        // Preserve generic type aliases that do not reference removed generic struct/enum
        // definitions so downstream diagnostics (e.g. unknown types) still fire.
        for ta in generic_aliases {
            if !self.type_references_generic_def(&ta.ty) {
                concrete_items.push(Item::TypeAlias(ta));
            }
        }

        // 2. Lower concrete `impl` blocks (and validate against traits)
        for imp in concrete_impls {
            let mut lowered_fns = self.lower_impl(&imp, &HashMap::new());
            for f in lowered_fns.drain(..) {
                self.fn_param_types.insert(
                    f.name.clone(),
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                );
                if let Some(ref rt) = f.return_type {
                    self.fn_ret_types.insert(f.name.clone(), rt.clone());
                }
                concrete_items.push(Item::Function(f));
            }
        }

        self.out_items = concrete_items;

        // 3. Fixpoint pass: lower closures, instantiate generic types & generic function calls,
        //    and resolve `PathCall` expressions.
        for _ in 0..32 {
            let prev_len = self.out_items.len();
            let mut snapshot = std::mem::take(&mut self.out_items);
            let mut new_items: Vec<Item> = Vec::new();

            for item in &mut snapshot {
                match item {
                    Item::Struct(s) => {
                        for f in &mut s.fields {
                            self.rewrite_type_expr(&mut f.ty, &mut new_items);
                        }
                        self.struct_field_defs.insert(
                            s.name.clone(),
                            s.fields
                                .iter()
                                .map(|f| (f.name.clone(), f.ty.clone()))
                                .collect(),
                        );
                        if let StructKind::Tuple(ref mut tys) = s.kind {
                            for t in tys {
                                self.rewrite_type_expr(t, &mut new_items);
                            }
                        }
                    }
                    Item::Enum(e) => {
                        for v in &mut e.variants {
                            match &mut v.kind {
                                VariantKind::Unit => {}
                                VariantKind::Tuple(ts) => {
                                    for t in ts {
                                        self.rewrite_type_expr(t, &mut new_items);
                                    }
                                }
                                VariantKind::Struct(fs) => {
                                    for f in fs {
                                        self.rewrite_type_expr(&mut f.ty, &mut new_items);
                                    }
                                }
                            }
                        }
                    }
                    Item::Effect(ef) => {
                        for op in &mut ef.operations {
                            for p in &mut op.params {
                                self.rewrite_type_expr(&mut p.ty, &mut new_items);
                            }
                            if let Some(ref mut rt) = op.return_type {
                                self.rewrite_type_expr(rt, &mut new_items);
                            }
                            for ft in &mut op.fails {
                                self.rewrite_type_expr(ft, &mut new_items);
                            }
                        }
                    }
                    Item::TypeAlias(ta) if ta.generics.is_empty() => {
                        self.rewrite_type_expr(&mut ta.ty, &mut new_items);
                    }
                    Item::Function(f) => {
                        for p in &mut f.params {
                            self.rewrite_type_expr(&mut p.ty, &mut new_items);
                        }
                        self.fn_param_types.insert(
                            f.name.clone(),
                            f.params.iter().map(|p| p.ty.clone()).collect(),
                        );
                        if let Some(ref mut rt) = f.return_type {
                            self.rewrite_type_expr(rt, &mut new_items);
                            self.fn_ret_types.insert(f.name.clone(), rt.clone());
                        }
                        for ft in &mut f.fails {
                            self.rewrite_type_expr(ft, &mut new_items);
                        }
                        let mut env: HashMap<String, TypeExpr> = HashMap::new();
                        for p in &f.params {
                            env.insert(p.name.clone(), p.ty.clone());
                        }
                        self.rewrite_block(
                            &mut f.body,
                            &mut env,
                            f.return_type.as_ref(),
                            &mut new_items,
                        );
                    }
                    Item::Static(st) => {
                        self.rewrite_type_expr(&mut st.ty, &mut new_items);
                        let mut env = HashMap::new();
                        self.rewrite_expr(&mut st.init, &mut env, Some(&st.ty), &mut new_items);
                    }
                    Item::Const(c) => {
                        self.rewrite_type_expr(&mut c.ty, &mut new_items);
                        let mut env = HashMap::new();
                        self.rewrite_expr(&mut c.init, &mut env, Some(&c.ty), &mut new_items);
                    }
                    _ => {}
                }
            }

            snapshot.extend(new_items);
            self.out_items = snapshot;
            if self.out_items.len() == prev_len {
                break;
            }
        }

        // 4. Reassign unique expr IDs across all items so `expr_types` has zero collisions
        let mut final_items = std::mem::take(&mut self.out_items);
        self.next_expr_id = 0;
        for item in &mut final_items {
            match item {
                Item::Function(f) => self.renumber_block(&mut f.body),
                Item::Static(st) => self.renumber_expr(&mut st.init),
                Item::Const(c) => self.renumber_expr(&mut c.init),
                _ => {}
            }
        }

        let errors = std::mem::take(&mut self.errors);
        (Program { items: final_items }, errors)
    }

    fn flatten_items(items: &[Item], out: &mut Vec<Item>) {
        for item in items {
            if let Item::Mod(m) = item {
                if let Some(ref sub) = m.items {
                    Self::flatten_items(sub, out);
                }
            } else {
                out.push(item.clone());
            }
        }
    }

    fn lower_impl(&mut self, imp: &ImplDef, subst: &HashMap<String, TypeExpr>) -> Vec<FnDef> {
        let mut target_ty = self.expand_type_alias(&subst_type_expr(&imp.target_type, subst));
        // Resolve generic target type name (e.g. `Option<i64>` -> `Option__i64`),
        // but preserve unshadowed builtin generic collections (`Vec<T>`, `Map<K, V>`, etc.)
        // under their base collection name so `ichor-typeck` resolves `Vec__<method>`.
        let target_name = match &target_ty.kind {
            TypeExprKind::Generic { name, .. } if self.is_builtin_collection(name) => name.clone(),
            TypeExprKind::Generic { .. } => {
                let mangled = mangle_type_expr(&target_ty);
                target_ty = TypeExpr {
                    kind: TypeExprKind::Named(mangled.clone()),
                    span: target_ty.span,
                };
                mangled
            }
            _ => mangle_type_expr(&target_ty),
        };

        let mut self_subst = subst.clone();
        self_subst.insert("Self".to_string(), target_ty.clone());

        let mut methods: Vec<FnDef> = imp
            .methods
            .iter()
            .map(|m| subst_fn_def(m, &self_subst))
            .collect();

        // Validate trait or effect impl and inject default methods
        if let Some(ref tr) = imp.trait_ref {
            let trait_name = base_type_name(tr);
            if self.effects.contains_key(&trait_name) {
                let effect_type_args = match &tr.kind {
                    TypeExprKind::Generic { args, .. } => args
                        .iter()
                        .filter_map(|a| match a {
                            TypeArg::Type(t) => Some(t.clone()),
                            TypeArg::ConstInt(_) => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let mut out = Vec::new();
                let mut recorded_methods = Vec::new();
                for mut m in methods {
                    let op_name = m.name.clone();
                    let mangled = format!("{}__{}__{}", target_name, trait_name, op_name);
                    recorded_methods.push((op_name, mangled.clone(), m.span));
                    if !self.mono_fns.contains(&mangled) {
                        self.mono_fns.insert(mangled.clone());
                        m.name = mangled;
                        out.push(m);
                    }
                }
                self.lowered_effect_impls.push(LoweredEffectImpl {
                    handler_type: target_name,
                    effect_name: trait_name,
                    effect_type_args,
                    methods: recorded_methods,
                    span: imp.span,
                });
                return out;
            }
            self.implemented_traits
                .insert((target_name.clone(), trait_name.clone()));
            if let Some(trait_def) = self.traits.get(&trait_name).cloned() {
                let impl_method_map: HashMap<String, &FnDef> =
                    methods.iter().map(|m| (m.name.clone(), m)).collect();
                let mut defaults_to_add = Vec::new();
                for tm in &trait_def.methods {
                    if let Some(found) = impl_method_map.get(&tm.sig.name) {
                        if found.params.len() != tm.sig.params.len() {
                            self.errors.push(Diagnostic::error(
                                "E0251",
                                format!(
                                    "method `{}` in `impl {} for {}` has {} parameter(s), but trait `{}` declares {}",
                                    tm.sig.name,
                                    trait_name,
                                    target_name,
                                    found.params.len(),
                                    trait_name,
                                    tm.sig.params.len()
                                ),
                                found.span,
                            ));
                        }
                    } else if let Some(ref def_body) = tm.default_body {
                        let def_fn = FnDef {
                            visibility: Visibility::Pub,
                            attrs: tm.sig.attrs.clone(),
                            is_unsafe: tm.sig.is_unsafe,
                            is_async: tm.sig.is_async,
                            is_const: tm.sig.is_const,
                            name: tm.sig.name.clone(),
                            generics: Vec::new(),
                            params: tm.sig.params.clone(),
                            return_type: tm.sig.return_type.clone(),
                            fails: tm.sig.fails.clone(),
                            needs: tm.sig.needs.clone(),
                            where_bounds: tm.sig.where_bounds.clone(),
                            body: def_body.clone(),
                            span: tm.span,
                        };
                        defaults_to_add.push(subst_fn_def(&def_fn, &self_subst));
                    } else {
                        self.errors.push(Diagnostic::error(
                            "E0246",
                            format!(
                                "missing method `{}` in `impl {} for {}`",
                                tm.sig.name, trait_name, target_name
                            ),
                            imp.span,
                        ));
                    }
                }
                methods.extend(defaults_to_add);
            } else {
                self.errors.push(Diagnostic::error(
                    "E0246",
                    format!("undefined trait `{}`", trait_name),
                    imp.span,
                ));
            }
        }

        // Mangle method names to `TargetName__method`
        let mut out = Vec::new();
        for mut m in methods {
            let mangled = format!("{}__{}", target_name, m.name);
            if !self.mono_fns.contains(&mangled) {
                self.mono_fns.insert(mangled.clone());
                m.name = mangled;
                out.push(m);
            }
        }
        out
    }

    fn instantiate_generic_type(
        &mut self,
        name: &str,
        args: &[TypeExpr],
        span: Span,
        new_items: &mut Vec<Item>,
    ) -> String {
        let synthetic = TypeExpr {
            kind: TypeExprKind::Generic {
                name: name.to_string(),
                args: args.iter().cloned().map(TypeArg::Type).collect(),
            },
            span,
        };
        let mangled = mangle_type_expr(&synthetic);

        if let Some(gstruct) = self.generic_structs.get(name).cloned() {
            if !self.mono_structs.contains(&mangled) {
                self.mono_structs.insert(mangled.clone());
                let mut subst = HashMap::new();
                for (tp, arg) in gstruct.generics.iter().zip(args.iter()) {
                    subst.insert(tp.name().to_string(), arg.clone());
                }
                let mut concrete = StructDef {
                    visibility: gstruct.visibility,
                    name: mangled.clone(),
                    generics: Vec::new(),
                    attrs: gstruct.attrs.clone(),
                    kind: gstruct.kind.clone(),
                    fields: gstruct
                        .fields
                        .iter()
                        .map(|f| FieldDef {
                            visibility: f.visibility,
                            name: f.name.clone(),
                            ty: subst_type_expr(&f.ty, &subst),
                            span: f.span,
                        })
                        .collect(),
                    span: gstruct.span,
                };
                for f in &mut concrete.fields {
                    self.rewrite_type_expr(&mut f.ty, new_items);
                }
                self.struct_field_defs.insert(
                    mangled.clone(),
                    concrete
                        .fields
                        .iter()
                        .map(|f| (f.name.clone(), f.ty.clone()))
                        .collect(),
                );
                self.specialized_struct_names.insert(mangled.clone());
                new_items.push(Item::Struct(concrete));
                self.instantiate_generic_impls_for(name, &subst, &mangled, new_items);
            }
            return mangled;
        }

        if let Some(genum) = self.generic_enums.get(name).cloned() {
            if !self.mono_enums.contains(&mangled) {
                self.mono_enums.insert(mangled.clone());
                let mut subst = HashMap::new();
                for (tp, arg) in genum.generics.iter().zip(args.iter()) {
                    subst.insert(tp.name().to_string(), arg.clone());
                }
                let mut variants = Vec::new();
                let mut vnames = HashSet::new();
                for v in &genum.variants {
                    vnames.insert(v.name.clone());
                    let kind = match &v.kind {
                        VariantKind::Unit => VariantKind::Unit,
                        VariantKind::Tuple(ts) => {
                            let mut mapped: Vec<TypeExpr> =
                                ts.iter().map(|t| subst_type_expr(t, &subst)).collect();
                            for t in &mut mapped {
                                self.rewrite_type_expr(t, new_items);
                            }
                            self.enum_variant_payloads
                                .insert((mangled.clone(), v.name.clone()), mapped.clone());
                            VariantKind::Tuple(mapped)
                        }
                        VariantKind::Struct(fs) => {
                            let mut mapped: Vec<FieldDef> = fs
                                .iter()
                                .map(|f| {
                                    let mut ty = subst_type_expr(&f.ty, &subst);
                                    self.rewrite_type_expr(&mut ty, new_items);
                                    FieldDef {
                                        visibility: f.visibility,
                                        name: f.name.clone(),
                                        ty,
                                        span: f.span,
                                    }
                                })
                                .collect();
                            VariantKind::Struct(std::mem::take(&mut mapped))
                        }
                    };
                    variants.push(VariantDef {
                        name: v.name.clone(),
                        kind,
                        span: v.span,
                    });
                }
                self.enum_variants.insert(mangled.clone(), vnames);
                self.specialized_enum_names.insert(mangled.clone());
                new_items.push(Item::Enum(EnumDef {
                    visibility: genum.visibility,
                    name: mangled.clone(),
                    generics: Vec::new(),
                    attrs: genum.attrs.clone(),
                    variants,
                    span: genum.span,
                }));
                self.instantiate_generic_impls_for(name, &subst, &mangled, new_items);
            }
            return mangled;
        }

        // Support instantiating a concrete struct that has generic impl blocks
        // (e.g. `struct Vec` with `impl<T> Vec<T>`).
        if let Some(cstruct) = self.concrete_structs.get(name).cloned() {
            if let Some(matching_imp) = self
                .generic_impls
                .iter()
                .find(|imp| {
                    base_type_name(&imp.target_type) == name && imp.generics.len() == args.len()
                })
                .cloned()
            {
                if !self.mono_structs.contains(&mangled) {
                    self.mono_structs.insert(mangled.clone());
                    let mut subst = HashMap::new();
                    for (tp, arg) in matching_imp.generics.iter().zip(args.iter()) {
                        subst.insert(tp.name().to_string(), arg.clone());
                    }
                    let mut concrete = StructDef {
                        visibility: cstruct.visibility,
                        name: mangled.clone(),
                        generics: Vec::new(),
                        attrs: cstruct.attrs.clone(),
                        kind: cstruct.kind.clone(),
                        fields: cstruct
                            .fields
                            .iter()
                            .map(|f| FieldDef {
                                visibility: f.visibility,
                                name: f.name.clone(),
                                ty: subst_type_expr(&f.ty, &subst),
                                span: f.span,
                            })
                            .collect(),
                        span: cstruct.span,
                    };
                    for f in &mut concrete.fields {
                        self.rewrite_type_expr(&mut f.ty, new_items);
                    }
                    self.struct_field_defs.insert(
                        mangled.clone(),
                        concrete
                            .fields
                            .iter()
                            .map(|f| (f.name.clone(), f.ty.clone()))
                            .collect(),
                    );
                    self.specialized_struct_names.insert(mangled.clone());
                    new_items.push(Item::Struct(concrete));
                    self.instantiate_generic_impls_for(name, &subst, &mangled, new_items);
                }
                return mangled;
            }
        }

        mangled
    }

    fn instantiate_generic_impls_for(
        &mut self,
        base_name: &str,
        subst: &HashMap<String, TypeExpr>,
        mangled_target: &str,
        new_items: &mut Vec<Item>,
    ) {
        let matching: Vec<ImplDef> = self
            .generic_impls
            .iter()
            .filter(|imp| base_type_name(&imp.target_type) == base_name)
            .cloned()
            .collect();
        for imp in matching {
            if let Some(ref tr) = imp.trait_ref {
                let tn = base_type_name(tr);
                self.implemented_traits
                    .insert((mangled_target.to_string(), tn));
            }
            let fns = self.lower_impl(&imp, subst);
            for mut f in fns {
                for p in &mut f.params {
                    self.rewrite_type_expr(&mut p.ty, new_items);
                }
                self.fn_param_types.insert(
                    f.name.clone(),
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                );
                if let Some(ref mut rt) = f.return_type {
                    self.rewrite_type_expr(rt, new_items);
                    self.fn_ret_types.insert(f.name.clone(), rt.clone());
                }
                self.specialized_fn_names.insert(f.name.clone());
                new_items.push(Item::Function(f));
            }
        }
    }

    fn rewrite_type_expr(&mut self, ty: &mut TypeExpr, new_items: &mut Vec<Item>) {
        let expanded = self.expand_type_alias(ty);
        if expanded.kind != ty.kind {
            ty.kind = expanded.kind;
        }
        match &mut ty.kind {
            TypeExprKind::Generic { name, args } => {
                let mut type_args = Vec::new();
                for a in args.iter_mut() {
                    if let TypeArg::Type(t) = a {
                        self.rewrite_type_expr(t, new_items);
                        type_args.push(t.clone());
                    }
                }
                let name_c = name.clone();
                if self.is_builtin_collection(&name_c) {
                    return;
                }
                let mangled = self.instantiate_generic_type(&name_c, &type_args, ty.span, new_items);
                ty.kind = TypeExprKind::Named(mangled);
            }
            TypeExprKind::Ref { inner, .. }
            | TypeExprKind::RawPtr { inner, .. }
            | TypeExprKind::Box(inner)
            | TypeExprKind::Slice(inner) => self.rewrite_type_expr(inner, new_items),
            TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
                self.rewrite_type_expr(elem, new_items)
            }
            TypeExprKind::Tuple(elems) => {
                for e in elems {
                    self.rewrite_type_expr(e, new_items);
                }
            }
            TypeExprKind::FnPtr { params, ret, .. } => {
                for p in params {
                    self.rewrite_type_expr(p, new_items);
                }
                if let Some(r) = ret {
                    self.rewrite_type_expr(r, new_items);
                }
            }
            _ => {}
        }
    }

    fn rewrite_block(
        &mut self,
        block: &mut Block,
        env: &mut HashMap<String, TypeExpr>,
        expected_ret: Option<&TypeExpr>,
        new_items: &mut Vec<Item>,
    ) {
        let mut local_env = env.clone();
        let old_stmts = std::mem::take(&mut block.stmts);
        let mut new_stmts = Vec::with_capacity(old_stmts.len());
        for mut stmt in old_stmts {
            match &mut stmt.kind {
                StmtKind::Let { name, ty, init, .. } => {
                    if let Some(ref mut t) = ty {
                        self.rewrite_type_expr(t, new_items);
                    }
                    let exp = ty.clone();
                    self.rewrite_expr(init, &mut local_env, exp.as_ref(), new_items);
                    let inferred = ty
                        .clone()
                        .or_else(|| self.quick_infer_type(init, &local_env));
                    if let Some(t) = inferred {
                        local_env.insert(name.clone(), t);
                    }
                }
                StmtKind::LetPat { ty, init, .. } => {
                    if let Some(ref mut t) = ty {
                        self.rewrite_type_expr(t, new_items);
                    }
                    let exp = ty.clone();
                    self.rewrite_expr(init, &mut local_env, exp.as_ref(), new_items);
                }
                StmtKind::Assign { target, value } => {
                    self.rewrite_expr(target, &mut local_env, None, new_items);
                    self.rewrite_expr(value, &mut local_env, None, new_items);
                }
                StmtKind::Expr(e) => {
                    self.rewrite_expr(e, &mut local_env, None, new_items);
                }
                StmtKind::If {
                    cond,
                    then_block,
                    else_block,
                } => {
                    self.rewrite_expr(cond, &mut local_env, None, new_items);
                    self.rewrite_block(then_block, &mut local_env, expected_ret, new_items);
                    if let Some(eb) = else_block {
                        self.rewrite_block(eb, &mut local_env, expected_ret, new_items);
                    }
                }
                StmtKind::While { cond, body } => {
                    self.rewrite_expr(cond, &mut local_env, None, new_items);
                    self.rewrite_block(body, &mut local_env, expected_ret, new_items);
                }
                StmtKind::For { pat, iter, body } => {
                    let for_span = stmt.span;
                    self.rewrite_expr(iter, &mut local_env, None, new_items);
                    let iter_ty = self.quick_infer_type(iter, &local_env);
                    let desugared = iter_ty.and_then(|it_ty| {
                        let base_name = match &it_ty.kind {
                            TypeExprKind::Named(n) => Some(n.clone()),
                            TypeExprKind::Ref { inner, .. } => match &inner.kind {
                                TypeExprKind::Named(n) => Some(n.clone()),
                                _ => None,
                            },
                            _ => None,
                        }?;
                        let next_fn = format!("{}__next", base_name);
                        let opt_ty = self.fn_ret_types.get(&next_fn)?.clone();
                        let opt_name = match &opt_ty.kind {
                            TypeExprKind::Named(n) if n.starts_with("Option__") => n.clone(),
                            _ => return None,
                        };
                        let elem_ty = self
                            .enum_variant_payloads
                            .get(&(opt_name.clone(), "Some".to_string()))
                            .and_then(|ts| ts.first())
                            .cloned()?;
                        Some((it_ty, opt_name, elem_ty))
                    });
                    if let Some((it_ty, opt_name, elem_ty)) = desugared {
                        let fid = self.next_for_id;
                        self.next_for_id += 1;
                        let iter_var = format!("__for_iter_{}", fid);
                        let elem_var = format!("__for_elem_{}", fid);
                        let iter_expr = iter.clone();
                        let mut loop_body = body.clone();
                        let pat_cloned = pat.clone();

                        // Bind pattern variables from `elem_var` at the start of `loop_body`
                        let mut bind_stmts: Vec<Stmt> = Vec::new();
                        let mut body_env = local_env.clone();
                        let make_ident = |n: String, id: LocalExprId| Expr {
                            module_id: ModuleId::SYNTHETIC,
                            id,
                            kind: ExprKind::Ident(n),
                            span: for_span,
                        };
                        match &pat_cloned.kind {
                            PatternKind::Wildcard => {}
                            PatternKind::Binding { name, mutable } => {
                                let eid = self.alloc_id();
                                bind_stmts.push(Stmt {
                                    kind: StmtKind::Let {
                                        name: name.clone(),
                                        mutable: *mutable,
                                        ty: None,
                                        init: make_ident(elem_var.clone(), eid),
                                    },
                                    span: for_span,
                                });
                                body_env.insert(name.clone(), elem_ty.clone());
                            }
                            PatternKind::Tuple(sub_pats) => {
                                let elem_struct_name = match &elem_ty.kind {
                                    TypeExprKind::Named(n) => Some(n.clone()),
                                    TypeExprKind::Ref { inner, .. } => match &inner.kind {
                                        TypeExprKind::Named(n) => Some(n.clone()),
                                        _ => None,
                                    },
                                    _ => None,
                                };
                                if let Some(fields) = elem_struct_name
                                    .as_ref()
                                    .and_then(|sn| self.struct_field_defs.get(sn))
                                    .cloned()
                                {
                                    for (sp, (fname, fty)) in sub_pats.iter().zip(fields.iter()) {
                                        if let PatternKind::Binding { name, mutable } = &sp.kind {
                                            let base_id = self.alloc_id();
                                            let fa_id = self.alloc_id();
                                            let field_expr = Expr {
                                                module_id: ModuleId::SYNTHETIC,
                                                id: fa_id,
                                                kind: ExprKind::FieldAccess {
                                                    base: Box::new(make_ident(
                                                        elem_var.clone(),
                                                        base_id,
                                                    )),
                                                    field: fname.clone(),
                                                },
                                                span: for_span,
                                            };
                                            // Auto-deref `&scalar_primitive` in tuple destructuring
                                            // so `for (k, v) in lookup.iter()` binds `k: i64`.
                                            let (init_expr, bound_ty) = match &fty.kind {
                                                TypeExprKind::Ref {
                                                    mutable: false,
                                                    inner,
                                                } if matches!(
                                                    &inner.kind,
                                                    TypeExprKind::Named(n)
                                                        if matches!(
                                                            n.as_str(),
                                                            "i8" | "i16"
                                                                | "i32"
                                                                | "i64"
                                                                | "u8"
                                                                | "u16"
                                                                | "u32"
                                                                | "u64"
                                                                | "f32"
                                                                | "f64"
                                                                | "bool"
                                                                | "char"
                                                        )
                                                ) =>
                                                {
                                                    let deref_id = self.alloc_id();
                                                    (
                                                        Expr {
                                                            module_id: ModuleId::SYNTHETIC,
                                                            id: deref_id,
                                                            kind: ExprKind::Deref(Box::new(
                                                                field_expr,
                                                            )),
                                                            span: for_span,
                                                        },
                                                        (**inner).clone(),
                                                    )
                                                }
                                                _ => (field_expr, fty.clone()),
                                            };
                                            bind_stmts.push(Stmt {
                                                kind: StmtKind::Let {
                                                    name: name.clone(),
                                                    mutable: *mutable,
                                                    ty: None,
                                                    init: init_expr,
                                                },
                                                span: for_span,
                                            });
                                            body_env.insert(name.clone(), bound_ty);
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                        self.rewrite_block(&mut loop_body, &mut body_env, expected_ret, new_items);
                        bind_stmts.extend(loop_body.stmts);
                        loop_body.stmts = bind_stmts;

                        let let_iter_stmt = Stmt {
                            kind: StmtKind::Let {
                                name: iter_var.clone(),
                                mutable: true,
                                ty: Some(it_ty),
                                init: iter_expr,
                            },
                            span: for_span,
                        };
                        let recv_id = self.alloc_id();
                        let next_call_id = self.alloc_id();
                        let some_body_id = self.alloc_id();
                        let none_body_id = self.alloc_id();
                        let match_id = self.alloc_id();
                        let cond_id = self.alloc_id();
                        let next_call = Expr {
                            module_id: ModuleId::SYNTHETIC,
                            id: next_call_id,
                            kind: ExprKind::MethodCall {
                                receiver: Box::new(make_ident(iter_var, recv_id)),
                                method: "next".to_string(),
                                args: Vec::new(),
                            },
                            span: for_span,
                        };
                        let some_arm = MatchArm {
                            pat: Pattern {
                                kind: PatternKind::TupleVariant {
                                    path: vec![opt_name.clone(), "Some".to_string()],
                                    fields: vec![Pattern {
                                        kind: PatternKind::Binding {
                                            name: elem_var,
                                            mutable: false,
                                        },
                                        span: for_span,
                                    }],
                                },
                                span: for_span,
                            },
                            guard: None,
                            body: Expr {
                                module_id: ModuleId::SYNTHETIC,
                                id: some_body_id,
                                kind: ExprKind::BlockExpr(loop_body),
                                span: for_span,
                            },
                            span: for_span,
                        };
                        let none_arm = MatchArm {
                            pat: Pattern {
                                kind: PatternKind::Path(vec![opt_name, "None".to_string()]),
                                span: for_span,
                            },
                            guard: None,
                            body: Expr {
                                module_id: ModuleId::SYNTHETIC,
                                id: none_body_id,
                                kind: ExprKind::BlockExpr(Block {
                                    stmts: vec![Stmt {
                                        kind: StmtKind::Break,
                                        span: for_span,
                                    }],
                                    tail_expr: None,
                                    span: for_span,
                                }),
                                span: for_span,
                            },
                            span: for_span,
                        };
                        let match_stmt = Stmt {
                            kind: StmtKind::Expr(Expr {
                                module_id: ModuleId::SYNTHETIC,
                                id: match_id,
                                kind: ExprKind::Match {
                                    scrutinee: Box::new(next_call),
                                    arms: vec![some_arm, none_arm],
                                },
                                span: for_span,
                            }),
                            span: for_span,
                        };
                        let while_stmt = Stmt {
                            kind: StmtKind::While {
                                cond: Expr {
                                    module_id: ModuleId::SYNTHETIC,
                                    id: cond_id,
                                    kind: ExprKind::BoolLit(true),
                                    span: for_span,
                                },
                                body: Block {
                                    stmts: vec![match_stmt],
                                    tail_expr: None,
                                    span: for_span,
                                },
                            },
                            span: for_span,
                        };
                        new_stmts.push(let_iter_stmt);
                        new_stmts.push(while_stmt);
                        continue;
                    }
                    self.rewrite_block(body, &mut local_env, expected_ret, new_items);
                }
                StmtKind::Loop { body } | StmtKind::Scope { body } => {
                    self.rewrite_block(body, &mut local_env, expected_ret, new_items);
                }
                StmtKind::Return(opt) => {
                    if let Some(e) = opt {
                        self.rewrite_expr(e, &mut local_env, expected_ret, new_items);
                    }
                }
                StmtKind::BreakVal(opt) => {
                    if let Some(e) = opt {
                        self.rewrite_expr(e, &mut local_env, None, new_items);
                    }
                }
                StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
            }
            new_stmts.push(stmt);
        }
        block.stmts = new_stmts;
        if let Some(ref mut tail) = block.tail_expr {
            self.rewrite_expr(tail, &mut local_env, expected_ret, new_items);
        } else if let Some(last) = block.stmts.last() {
            let promote = matches!(
                &last.kind,
                StmtKind::If {
                    then_block,
                    else_block: Some(eb),
                    ..
                } if then_block.tail_expr.is_some() || eb.tail_expr.is_some()
            );
            if promote {
                if let Some(Stmt {
                    kind:
                        StmtKind::If {
                            cond,
                            then_block,
                            else_block: Some(eb),
                        },
                    span,
                }) = block.stmts.pop()
                {
                    let eb_span = eb.span;
                    block.tail_expr = Some(Box::new(Expr {
                        module_id: ModuleId::SYNTHETIC,
                        id: self.alloc_id(),
                        kind: ExprKind::IfExpr {
                            cond: Box::new(cond),
                            then_block,
                            else_branch: Some(Box::new(Expr {
                                module_id: ModuleId::SYNTHETIC,
                                id: self.alloc_id(),
                                kind: ExprKind::BlockExpr(eb),
                                span: eb_span,
                            })),
                        },
                        span,
                    }));
                }
            }
        }
    }

    fn rewrite_expr(
        &mut self,
        expr: &mut Expr,
        env: &mut HashMap<String, TypeExpr>,
        expected: Option<&TypeExpr>,
        new_items: &mut Vec<Item>,
    ) {
        let span = expr.span;
        match &mut expr.kind {
            ExprKind::Unary { expr: inner, .. }
            | ExprKind::Borrow { expr: inner, .. }
            | ExprKind::Move(inner)
            | ExprKind::MutArg(inner)
            | ExprKind::Deref(inner)
            | ExprKind::FieldAccess { base: inner, .. }
            | ExprKind::TupleIndex { base: inner, .. }
            | ExprKind::TryOp(inner)
            | ExprKind::Await(inner) => {
                self.rewrite_expr(inner, env, None, new_items);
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
                self.rewrite_expr(lhs, env, None, new_items);
                self.rewrite_expr(rhs, env, None, new_items);
            }
            ExprKind::ArrayLit(es) | ExprKind::Tuple(es) => {
                for e in es {
                    self.rewrite_expr(e, env, None, new_items);
                }
            }
            ExprKind::StringInterp { exprs, .. } => {
                for e in exprs {
                    self.rewrite_expr(e, env, None, new_items);
                }
            }
            ExprKind::ArrayRepeat { value, .. } => {
                self.rewrite_expr(value, env, None, new_items);
            }
            ExprKind::Cast { expr: inner, ty } => {
                self.rewrite_expr(inner, env, None, new_items);
                self.rewrite_type_expr(ty, new_items);
            }
            ExprKind::UnsafeBlock(b) | ExprKind::BlockExpr(b) => {
                self.rewrite_block(b, env, expected, new_items);
            }
            ExprKind::LoopExpr(b) => {
                self.rewrite_block(b, env, None, new_items);
            }
            ExprKind::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                self.rewrite_block(try_block, env, expected, new_items);
                self.rewrite_block(catch_block, env, expected, new_items);
            }
            ExprKind::Provide { bindings, body } => {
                for (_, ex) in bindings {
                    self.rewrite_expr(ex, env, None, new_items);
                }
                self.rewrite_block(body, env, expected, new_items);
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                self.rewrite_expr(cond, env, None, new_items);
                self.rewrite_block(then_block, env, expected, new_items);
                if let Some(eb) = else_branch {
                    self.rewrite_expr(eb, env, expected, new_items);
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.rewrite_expr(scrutinee, env, None, new_items);
                for arm in arms {
                    if let Some(ref mut g) = arm.guard {
                        self.rewrite_expr(g, env, None, new_items);
                    }
                    self.rewrite_expr(&mut arm.body, env, expected, new_items);
                }
            }
            ExprKind::MethodCall {
                receiver,
                method,
                args,
            } => {
                self.rewrite_expr(receiver, env, None, new_items);
                let recv_ty = self.quick_infer_type(receiver, env);
                let expected_args = recv_ty
                    .as_ref()
                    .map(|rt| self.infer_method_closure_expected(rt, method, args, env, span))
                    .unwrap_or_default();
                for (i, a) in args.iter_mut().enumerate() {
                    let arg_exp = expected_args.get(i).and_then(|o| o.as_ref());
                    self.rewrite_expr(a, env, arg_exp, new_items);
                }
            }
            ExprKind::CallExpr { callee, args } => {
                self.rewrite_expr(callee, env, None, new_items);
                for a in args {
                    self.rewrite_expr(a, env, None, new_items);
                }
            }
            ExprKind::SimdAssociatedCall { ty, args, .. } => {
                self.rewrite_type_expr(ty, new_items);
                for a in args {
                    self.rewrite_expr(a, env, None, new_items);
                }
            }
            ExprKind::StructLit {
                name,
                type_args,
                fields,
            } => {
                for ta in type_args.iter_mut() {
                    self.rewrite_type_expr(ta, new_items);
                }
                for (_, v) in fields.iter_mut() {
                    self.rewrite_expr(v, env, None, new_items);
                }
                if !type_args.is_empty() {
                    let mangled =
                        self.instantiate_generic_type(name, type_args, span, new_items);
                    *name = mangled;
                    type_args.clear();
                } else if self.generic_structs.contains_key(name)
                    || self.concrete_structs.contains_key(name)
                {
                    if let Some(TypeExpr {
                        kind: TypeExprKind::Named(exp_name),
                        ..
                    }) = expected
                    {
                        if exp_name.starts_with(&format!("{}__", name)) {
                            *name = exp_name.clone();
                        }
                    }
                }
            }
            ExprKind::EnumVariant {
                enum_name,
                fields,
                ..
            } => match fields {
                EnumVariantInit::Unit => {
                    if let Some(en) = enum_name {
                        if self.generic_enums.contains_key(en) {
                            if let Some(TypeExpr {
                                kind: TypeExprKind::Named(exp_name),
                                ..
                            }) = expected
                            {
                                if exp_name.starts_with(&format!("{}__", en)) {
                                    *en = exp_name.clone();
                                }
                            }
                        }
                    }
                }
                EnumVariantInit::Tuple(args) => {
                    for a in args {
                        self.rewrite_expr(a, env, None, new_items);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, v) in fs {
                        self.rewrite_expr(v, env, None, new_items);
                    }
                }
            },
            ExprKind::PathExpr(path) => {
                if path.len() == 2 {
                    let head = path[0].clone();
                    let tail = path[1].clone();
                    let is_concrete_enum = self
                        .enum_variants
                        .get(&head)
                        .map(|vs| vs.contains(&tail))
                        .unwrap_or(false);
                    let is_generic_enum = self
                        .generic_enum_variants
                        .get(&head)
                        .map(|vs| vs.contains(&tail))
                        .unwrap_or(false);
                    if is_concrete_enum {
                        expr.kind = ExprKind::EnumVariant {
                            enum_name: Some(head),
                            variant: tail,
                            fields: EnumVariantInit::Unit,
                        };
                    } else if is_generic_enum {
                        let resolved_enum = self.resolve_generic_enum_for_variant(
                            &head, &tail, &[], env, expected, span, new_items,
                        );
                        expr.kind = ExprKind::EnumVariant {
                            enum_name: resolved_enum,
                            variant: tail,
                            fields: EnumVariantInit::Unit,
                        };
                    }
                }
            }
            ExprKind::PathCall {
                path,
                type_args,
                args,
            } => {
                for ta in type_args.iter_mut() {
                    if let TypeArg::Type(t) = ta {
                        self.rewrite_type_expr(t, new_items);
                    }
                }
                for a in args.iter_mut() {
                    self.rewrite_expr(a, env, None, new_items);
                }
                // Preserve effect operation calls (`Effect::op(...)`) and builtin collection
                // constructors (`Vec::new()`, `Map::new()`, `Set::new()`) intact for ichor-typeck.
                if path.len() >= 2 {
                    let prefix = &path[path.len() - 2];
                    if self.effects.contains_key(prefix) || self.is_builtin_collection(prefix) {
                        return;
                    }
                }
                if path.len() == 2 {
                    let head = path[0].clone();
                    let tail = path[1].clone();
                    let is_concrete_enum = self
                        .enum_variants
                        .get(&head)
                        .map(|vs| vs.contains(&tail))
                        .unwrap_or(false);
                    let is_generic_enum = self
                        .generic_enum_variants
                        .get(&head)
                        .map(|vs| vs.contains(&tail))
                        .unwrap_or(false);
                    if self.effects.contains_key(&head) {
                        // Preserve `Effect::op(args)` for effect typechecking and MIR evidence lowering.
                    } else if is_concrete_enum {
                        let taken_args = std::mem::take(args);
                        expr.kind = ExprKind::EnumVariant {
                            enum_name: Some(head),
                            variant: tail,
                            fields: EnumVariantInit::Tuple(taken_args),
                        };
                    } else if is_generic_enum {
                        let resolved_enum = self.resolve_generic_enum_for_variant(
                            &head, &tail, args, env, expected, span, new_items,
                        );
                        let taken_args = std::mem::take(args);
                        expr.kind = ExprKind::EnumVariant {
                            enum_name: resolved_enum,
                            variant: tail,
                            fields: EnumVariantInit::Tuple(taken_args),
                        };
                    } else {
                        let taken_args = std::mem::take(args);
                        let targs: Vec<TypeExpr> = type_args
                            .iter()
                            .filter_map(|ta| match ta {
                                TypeArg::Type(t) => Some(t.clone()),
                                TypeArg::ConstInt(_) => None,
                            })
                            .collect();
                        let callee = if !targs.is_empty()
                            && (self.generic_structs.contains_key(&head)
                                || self.concrete_structs.contains_key(&head))
                        {
                            let mangled_ty =
                                self.instantiate_generic_type(&head, &targs, span, new_items);
                            format!("{}__{}", mangled_ty, tail)
                        } else if let Some(TypeExpr {
                            kind: TypeExprKind::Named(exp_name),
                            ..
                        }) = expected
                        {
                            if exp_name.starts_with(&format!("{}__", head)) {
                                format!("{}__{}", exp_name, tail)
                            } else {
                                let mangled = format!("{}__{}", head, tail);
                                if self.mono_fns.contains(&mangled)
                                    || self.mono_structs.contains(&head)
                                {
                                    mangled
                                } else {
                                    tail
                                }
                            }
                        } else {
                            let mangled = format!("{}__{}", head, tail);
                            if self.mono_fns.contains(&mangled)
                                || self.mono_structs.contains(&head)
                            {
                                mangled
                            } else {
                                tail
                            }
                        };
                        expr.kind = ExprKind::Call {
                            callee,
                            type_args: Vec::new(),
                            args: taken_args,
                        };
                    }
                } else if !path.is_empty() {
                    let callee = path.last().unwrap().clone();
                    let taken_args = std::mem::take(args);
                    expr.kind = ExprKind::Call {
                        callee,
                        type_args: Vec::new(),
                        args: taken_args,
                    };
                }
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                for ta in type_args.iter_mut() {
                    self.rewrite_type_expr(ta, new_items);
                }
                for a in args.iter_mut() {
                    self.rewrite_expr(a, env, None, new_items);
                }
                // Check unqualified prelude/enum tuple constructors like `Some(x)`, `Ok(x)`, `Err(e)`
                if (callee == "Some" || callee == "Ok" || callee == "Err")
                    && !self.generic_fns.contains_key(callee)
                {
                    let generic_enum_name = if callee == "Some" { "Option" } else { "Result" };
                    if self.generic_enums.contains_key(generic_enum_name) {
                        let resolved_enum = self.resolve_generic_enum_for_variant(
                            generic_enum_name,
                            callee,
                            args,
                            env,
                            expected,
                            span,
                            new_items,
                        );
                        let vname = callee.clone();
                        let taken_args = std::mem::take(args);
                        expr.kind = ExprKind::EnumVariant {
                            enum_name: resolved_enum,
                            variant: vname,
                            fields: EnumVariantInit::Tuple(taken_args),
                        };
                        return;
                    }
                }
                // Check capturing closure call: `let f = |x| x + cap; f(12)` -> `__closure_env_N__call(&f, 12)`
                if let Some(TypeExpr {
                    kind: TypeExprKind::Named(sname),
                    ..
                }) = env.get(callee)
                {
                    if sname.starts_with("__closure_env_") {
                        let call_fn = format!("{}__call", sname);
                        let env_arg = Expr {
                            module_id: ModuleId::SYNTHETIC,
                            id: self.alloc_id(),
                            kind: ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(Expr {
                                    module_id: ModuleId::SYNTHETIC,
                                    id: self.alloc_id(),
                                    kind: ExprKind::Ident(callee.clone()),
                                    span,
                                }),
                            },
                            span,
                        };
                        let mut new_args = Vec::with_capacity(args.len() + 1);
                        new_args.push(env_arg);
                        new_args.extend(std::mem::take(args));
                        *callee = call_fn;
                        *args = new_args;
                        return;
                    }
                }
                // Check generic function instantiation
                if let Some(gfn) = self.generic_fns.get(callee).cloned() {
                    let inferred_args =
                        self.infer_fn_type_args(&gfn, type_args, args, env, span);
                    if inferred_args.len() == gfn.generics.len() {
                        let mangled =
                            self.instantiate_generic_fn(&gfn, &inferred_args, span, new_items);
                        *callee = mangled;
                        type_args.clear();
                    }
                }
            }
            ExprKind::Closure {
                params,
                body,
            } => {
                for (_, opt_t) in params.iter_mut() {
                    if let Some(ref mut t) = opt_t {
                        self.rewrite_type_expr(t, new_items);
                    }
                }
                let mut inner_env = env.clone();
                for (pname, opt_t) in params.iter() {
                    let pty = opt_t.clone().unwrap_or(TypeExpr {
                        kind: TypeExprKind::Named("i64".to_string()),
                        span,
                    });
                    inner_env.insert(pname.clone(), pty);
                }
                self.rewrite_expr(body, &mut inner_env, None, new_items);

                // Collect captured local variables from enclosing `env`
                let param_names: HashSet<String> =
                    params.iter().map(|(n, _)| n.clone()).collect();
                let mut free_vars: Vec<String> = Vec::new();
                collect_free_vars(body, &param_names, env, &mut free_vars);

                let cid = self.next_closure_id;
                self.next_closure_id += 1;

                // Determine parameter & return types (from explicit annotations, expected FnPtr, or default i64)
                let (exp_params, exp_ret) = match expected {
                    Some(TypeExpr {
                        kind:
                            TypeExprKind::FnPtr {
                                params: ep,
                                ret: er,
                                ..
                            },
                        ..
                    }) => (Some(ep.clone()), er.as_ref().map(|r| r.as_ref().clone())),
                    _ => (None, None),
                };

                let concrete_params: Vec<Param> = params
                    .iter()
                    .enumerate()
                    .map(|(idx, (pname, opt_t))| {
                        let ty = opt_t
                            .clone()
                            .or_else(|| exp_params.as_ref().and_then(|ep| ep.get(idx).cloned()))
                            .unwrap_or(TypeExpr {
                                kind: TypeExprKind::Named("i64".to_string()),
                                span,
                            });
                        Param {
                            name: pname.clone(),
                            mutable: false,
                            mode: ParamMode::Borrow,
                            ty,
                            span,
                        }
                    })
                    .collect();

                let ret_ty = exp_ret
                    .or_else(|| self.quick_infer_type(body, &inner_env))
                    .unwrap_or(TypeExpr {
                        kind: TypeExprKind::Named("i64".to_string()),
                        span,
                    });

                let body_expr = body.as_ref().clone();

                if free_vars.is_empty() {
                    let fn_name = format!("__closure_{}{}", self.closure_module_prefix, cid);
                    self.fn_ret_types.insert(fn_name.clone(), ret_ty.clone());
                    let fn_def = FnDef {
                        visibility: Visibility::Private,
                        attrs: Vec::new(),
                        is_unsafe: false,
                        is_async: false,
                        is_const: false,
                        name: fn_name.clone(),
                        generics: Vec::new(),
                        params: concrete_params,
                        return_type: Some(ret_ty),
                        fails: Vec::new(),
                        needs: Vec::new(),
                        where_bounds: Vec::new(),
                        body: Block {
                            stmts: Vec::new(),
                            tail_expr: Some(Box::new(body_expr)),
                            span,
                        },
                        span,
                    };
                    self.mono_fns.insert(fn_name.clone());
                    new_items.push(Item::Function(fn_def));
                    expr.kind = ExprKind::Ident(fn_name);
                } else {
                    // Capturing closure -> generate environment struct + `__call` method
                    let env_struct_name =
                        format!("__closure_env_{}{}", self.closure_module_prefix, cid);
                    let mut struct_fields = Vec::new();
                    let mut lit_fields = Vec::new();
                    let mut capture_set = HashSet::new();
                    for v in &free_vars {
                        capture_set.insert(v.clone());
                        let vty = env.get(v).cloned().unwrap_or(TypeExpr {
                            kind: TypeExprKind::Named("i64".to_string()),
                            span,
                        });
                        struct_fields.push(FieldDef {
                            visibility: Visibility::Private,
                            name: v.clone(),
                            ty: vty,
                            span,
                        });
                        lit_fields.push((
                            v.clone(),
                            Expr {
                                module_id: ModuleId::SYNTHETIC,
                                id: self.alloc_id(),
                                kind: ExprKind::Ident(v.clone()),
                                span,
                            },
                        ));
                    }
                    self.mono_structs.insert(env_struct_name.clone());
                    new_items.push(Item::Struct(StructDef {
                        visibility: Visibility::Private,
                        name: env_struct_name.clone(),
                        generics: Vec::new(),
                        attrs: StructAttrs::default(),
                        kind: StructKind::Named,
                        fields: struct_fields,
                        span,
                    }));

                    let mut rewritten_body = body_expr;
                    rewrite_captured_idents(&mut rewritten_body, &capture_set);

                    let mut call_params = vec![Param {
                        name: "__env".to_string(),
                        mutable: false,
                        mode: ParamMode::Borrow,
                        ty: TypeExpr {
                            kind: TypeExprKind::Ref {
                                mutable: false,
                                inner: Box::new(TypeExpr {
                                    kind: TypeExprKind::Named(env_struct_name.clone()),
                                    span,
                                }),
                            },
                            span,
                        },
                        span,
                    }];
                    call_params.extend(concrete_params);

                    let call_fn_name = format!("{}__call", env_struct_name);
                    self.fn_ret_types.insert(call_fn_name.clone(), ret_ty.clone());
                    self.mono_fns.insert(call_fn_name.clone());
                    new_items.push(Item::Function(FnDef {
                        visibility: Visibility::Private,
                        attrs: Vec::new(),
                        is_unsafe: false,
                        is_async: false,
                        is_const: false,
                        name: call_fn_name,
                        generics: Vec::new(),
                        params: call_params,
                        return_type: Some(ret_ty),
                        fails: Vec::new(),
                        needs: Vec::new(),
                        where_bounds: Vec::new(),
                        body: Block {
                            stmts: Vec::new(),
                            tail_expr: Some(Box::new(rewritten_body)),
                            span,
                        },
                        span,
                    }));

                    expr.kind = ExprKind::StructLit {
                        name: env_struct_name,
                        type_args: Vec::new(),
                        fields: lit_fields,
                    };
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_generic_enum_for_variant(
        &mut self,
        generic_name: &str,
        variant: &str,
        args: &[Expr],
        env: &HashMap<String, TypeExpr>,
        expected: Option<&TypeExpr>,
        span: Span,
        new_items: &mut Vec<Item>,
    ) -> Option<String> {
        if let Some(TypeExpr {
            kind: TypeExprKind::Named(exp_name),
            ..
        }) = expected
        {
            if exp_name.starts_with(&format!("{}__", generic_name)) {
                return Some(exp_name.clone());
            }
        }
        // Try to infer from argument types for Option::Some(x)
        if generic_name == "Option" && variant == "Some" && args.len() == 1 {
            if let Some(arg_ty) = self.quick_infer_type(&args[0], env) {
                let mangled =
                    self.instantiate_generic_type("Option", &[arg_ty], span, new_items);
                return Some(mangled);
            }
        }
        None
    }

    fn infer_fn_type_args(
        &self,
        gfn: &FnDef,
        explicit: &[TypeExpr],
        args: &[Expr],
        env: &HashMap<String, TypeExpr>,
        _span: Span,
    ) -> Vec<TypeExpr> {
        if !explicit.is_empty() {
            return explicit
                .iter()
                .map(|t| self.expand_type_alias(t))
                .collect();
        }
        let tp_set: HashSet<&str> = gfn.generics.iter().map(|g| g.name()).collect();
        let mut inferred: HashMap<String, TypeExpr> = HashMap::new();
        for (param, arg) in gfn.params.iter().zip(args.iter()) {
            if let Some(arg_ty) = self.quick_infer_type(arg, env) {
                let param_expanded = self.expand_type_alias(&param.ty);
                let arg_expanded = self.expand_type_alias(&arg_ty);
                self.unify_type_expr(&param_expanded, &arg_expanded, &tp_set, &mut inferred);
            }
        }
        let mut out = Vec::new();
        for tp in &gfn.generics {
            if let Some(t) = inferred.get(tp.name()) {
                out.push(self.expand_type_alias(t));
            }
        }
        out
    }

    fn unify_type_expr(
        &self,
        param_ty: &TypeExpr,
        arg_ty: &TypeExpr,
        tp_set: &HashSet<&str>,
        out: &mut HashMap<String, TypeExpr>,
    ) {
        let param_ty = self.expand_type_alias(param_ty);
        let arg_ty = self.expand_type_alias(arg_ty);
        match (&param_ty.kind, &arg_ty.kind) {
            (TypeExprKind::Named(n), _) if tp_set.contains(n.as_str()) => {
                out.entry(n.clone()).or_insert_with(|| arg_ty.clone());
            }
            (TypeExprKind::Ref { inner: pi, .. }, TypeExprKind::Ref { inner: ai, .. })
            | (TypeExprKind::RawPtr { inner: pi, .. }, TypeExprKind::RawPtr { inner: ai, .. })
            | (TypeExprKind::Box(pi), TypeExprKind::Box(ai))
            | (TypeExprKind::Slice(pi), TypeExprKind::Slice(ai))
            | (TypeExprKind::Array { elem: pi, .. }, TypeExprKind::Array { elem: ai, .. }) => {
                self.unify_type_expr(pi, ai, tp_set, out);
            }
            (TypeExprKind::Ref { inner: pi, .. }, _) => {
                self.unify_type_expr(pi, &arg_ty, tp_set, out);
            }
            (TypeExprKind::Tuple(ps), TypeExprKind::Tuple(as_)) => {
                for (p, a) in ps.iter().zip(as_.iter()) {
                    self.unify_type_expr(p, a, tp_set, out);
                }
            }
            (
                TypeExprKind::Generic {
                    name: pn,
                    args: pargs,
                },
                TypeExprKind::Generic {
                    name: an,
                    args: aargs,
                },
            ) if pn == an => {
                for (pa, aa) in pargs.iter().zip(aargs.iter()) {
                    if let (TypeArg::Type(pt), TypeArg::Type(at)) = (pa, aa) {
                        self.unify_type_expr(pt, at, tp_set, out);
                    }
                }
            }
            (
                TypeExprKind::FnPtr {
                    params: pp,
                    ret: pr,
                    ..
                },
                TypeExprKind::FnPtr {
                    params: ap,
                    ret: ar,
                    ..
                },
            ) => {
                for (p, a) in pp.iter().zip(ap.iter()) {
                    self.unify_type_expr(p, a, tp_set, out);
                }
                if let (Some(pr), Some(ar)) = (pr, ar) {
                    self.unify_type_expr(pr, ar, tp_set, out);
                }
            }
            _ => {}
        }
    }

    fn instantiate_generic_fn(
        &mut self,
        gfn: &FnDef,
        type_args: &[TypeExpr],
        call_span: Span,
        new_items: &mut Vec<Item>,
    ) -> String {
        let expanded_args: Vec<TypeExpr> = type_args
            .iter()
            .map(|ta| self.expand_type_alias(ta))
            .collect();
        let mut mangled = gfn.name.clone();
        for ta in &expanded_args {
            mangled.push_str("__");
            mangled.push_str(&mangle_type_expr(ta));
        }

        // Validate trait bounds on generic parameters
        for (gp, ta) in gfn.generics.iter().zip(expanded_args.iter()) {
            let ta_name = mangle_type_expr(ta);
            if let GenericParam::Type { bounds, .. } = gp {
                for bound_path in bounds {
                    if let Some(bound) = bound_path.last() {
                        if matches!(bound.as_str(), "Send" | "Sync") {
                            continue;
                        }
                        if !self
                            .implemented_traits
                            .contains(&(ta_name.clone(), bound.clone()))
                        {
                            self.errors.push(Diagnostic::error(
                                "E0252",
                                format!(
                                    "type `{}` does not implement trait `{}` required by `{}`",
                                    ta_name, bound, gfn.name
                                ),
                                call_span,
                            ));
                        }
                    }
                }
            }
        }

        if !self.mono_fns.contains(&mangled) {
            self.mono_fns.insert(mangled.clone());
            let mut subst = HashMap::new();
            for (gp, ta) in gfn.generics.iter().zip(expanded_args.iter()) {
                subst.insert(gp.name().to_string(), ta.clone());
            }
            let mut concrete = subst_fn_def(gfn, &subst);
            concrete.name = mangled.clone();
            concrete.generics.clear();
            if let Some(ref rt) = concrete.return_type {
                self.fn_ret_types.insert(mangled.clone(), rt.clone());
            }
            self.specialized_fn_names.insert(mangled.clone());
            new_items.push(Item::Function(concrete));
        }
        mangled
    }

    fn infer_method_closure_expected(
        &self,
        recv_ty: &TypeExpr,
        method: &str,
        args: &[Expr],
        env: &HashMap<String, TypeExpr>,
        span: Span,
    ) -> Vec<Option<TypeExpr>> {
        let base_ty = match &recv_ty.kind {
            TypeExprKind::Ref { inner, .. } | TypeExprKind::Box(inner) => {
                self.expand_type_alias(inner)
            }
            _ => self.expand_type_alias(recv_ty),
        };
        let bool_ty = TypeExpr {
            kind: TypeExprKind::Named("bool".to_string()),
            span,
        };
        match &base_ty.kind {
            TypeExprKind::Generic { name, args: gargs }
                if self.is_builtin_collection(name) && name == "Vec" =>
            {
                let elem = match gargs.first() {
                    Some(TypeArg::Type(t)) => t.clone(),
                    _ => TypeExpr {
                        kind: TypeExprKind::Named("i64".to_string()),
                        span,
                    },
                };
                match method {
                    "retain" | "filter_cloned" => {
                        let pred = TypeExpr {
                            kind: TypeExprKind::FnPtr {
                                params: vec![TypeExpr {
                                    kind: TypeExprKind::Ref {
                                        mutable: false,
                                        inner: Box::new(elem),
                                    },
                                    span,
                                }],
                                ret: Some(Box::new(bool_ty)),
                                is_unsafe: false,
                            },
                            span,
                        };
                        vec![Some(pred)]
                    }
                    _ => Vec::new(),
                }
            }
            TypeExprKind::Generic { name, args: gargs }
                if self.is_builtin_collection(name)
                    && matches!(name.as_str(), "Iter" | "IterMut" | "IntoIter") =>
            {
                let elem = match gargs.first() {
                    Some(TypeArg::Type(t)) => t.clone(),
                    _ => TypeExpr {
                        kind: TypeExprKind::Named("i64".to_string()),
                        span,
                    },
                };
                let yielded = match name.as_str() {
                    "Iter" => TypeExpr {
                        kind: TypeExprKind::Ref {
                            mutable: false,
                            inner: Box::new(elem.clone()),
                        },
                        span,
                    },
                    "IterMut" => TypeExpr {
                        kind: TypeExprKind::Ref {
                            mutable: true,
                            inner: Box::new(elem.clone()),
                        },
                        span,
                    },
                    _ => elem.clone(),
                };
                match method {
                    "filter" | "any" | "all" | "find" => {
                        let pred = TypeExpr {
                            kind: TypeExprKind::FnPtr {
                                params: vec![yielded],
                                ret: Some(Box::new(bool_ty)),
                                is_unsafe: false,
                            },
                            span,
                        };
                        vec![Some(pred)]
                    }
                    "map" => {
                        let fn_hint = TypeExpr {
                            kind: TypeExprKind::FnPtr {
                                params: vec![yielded],
                                ret: Some(Box::new(elem)),
                                is_unsafe: false,
                            },
                            span,
                        };
                        vec![Some(fn_hint)]
                    }
                    "fold" => {
                        let acc_ty = args
                            .first()
                            .and_then(|a| self.quick_infer_type(a, env))
                            .unwrap_or(TypeExpr {
                                kind: TypeExprKind::Named("i64".to_string()),
                                span,
                            });
                        let f_hint = TypeExpr {
                            kind: TypeExprKind::FnPtr {
                                params: vec![acc_ty.clone(), yielded],
                                ret: Some(Box::new(acc_ty)),
                                is_unsafe: false,
                            },
                            span,
                        };
                        vec![None, Some(f_hint)]
                    }
                    _ => Vec::new(),
                }
            }
            TypeExprKind::Named(sname) => {
                if let Some(params) = self.fn_param_types.get(&format!("{}__{}", sname, method)) {
                    params.iter().skip(1).map(|p| Some(p.clone())).collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn quick_infer_type(
        &self,
        expr: &Expr,
        env: &HashMap<String, TypeExpr>,
    ) -> Option<TypeExpr> {
        let span = expr.span;
        match &expr.kind {
            ExprKind::IntLit(_) => Some(TypeExpr {
                kind: TypeExprKind::Named("i64".to_string()),
                span,
            }),
            ExprKind::FloatLit(_) => Some(TypeExpr {
                kind: TypeExprKind::Named("f64".to_string()),
                span,
            }),
            ExprKind::BoolLit(_) => Some(TypeExpr {
                kind: TypeExprKind::Named("bool".to_string()),
                span,
            }),
            ExprKind::CharLit(_) => Some(TypeExpr {
                kind: TypeExprKind::Named("char".to_string()),
                span,
            }),
            ExprKind::StringLit(_) | ExprKind::StringInterp { .. } => Some(TypeExpr {
                kind: TypeExprKind::Named("str".to_string()),
                span,
            }),
            ExprKind::UnitLit => Some(TypeExpr {
                kind: TypeExprKind::Unit,
                span,
            }),
            ExprKind::Ident(n) => env.get(n).cloned(),
            ExprKind::Move(inner) | ExprKind::MutArg(inner) => self.quick_infer_type(inner, env),
            ExprKind::Cast { ty, .. } => Some(self.expand_type_alias(ty)),
            ExprKind::Borrow {
                mutable,
                expr: inner,
            } => {
                let inner_ty = self.quick_infer_type(inner, env)?;
                Some(TypeExpr {
                    kind: TypeExprKind::Ref {
                        mutable: *mutable,
                        inner: Box::new(inner_ty),
                    },
                    span,
                })
            }
            ExprKind::StructLit { name, .. } => Some(TypeExpr {
                kind: TypeExprKind::Named(name.clone()),
                span,
            }),
            ExprKind::EnumVariant {
                enum_name: Some(en),
                ..
            } => Some(TypeExpr {
                kind: TypeExprKind::Named(en.clone()),
                span,
            }),
            ExprKind::Tuple(elems) => {
                let mut tys = Vec::with_capacity(elems.len());
                for e in elems {
                    tys.push(self.quick_infer_type(e, env)?);
                }
                Some(TypeExpr {
                    kind: TypeExprKind::Tuple(tys),
                    span,
                })
            }
            ExprKind::Call { callee, .. } => {
                if let Some(var_ty) = env.get(callee) {
                    let expanded = self.expand_type_alias(var_ty);
                    if let TypeExprKind::FnPtr { ret: Some(r), .. } = expanded.kind {
                        return Some(*r);
                    }
                }
                self.fn_ret_types
                    .get(callee)
                    .map(|rt| self.expand_type_alias(rt))
            }
            ExprKind::MethodCall {
                receiver, method, ..
            } => {
                let recv_ty = self.quick_infer_type(receiver, env)?;
                let base_ty = match &recv_ty.kind {
                    TypeExprKind::Ref { inner, .. } | TypeExprKind::Box(inner) => {
                        self.expand_type_alias(inner)
                    }
                    _ => self.expand_type_alias(&recv_ty),
                };
                match &base_ty.kind {
                    TypeExprKind::Generic { name, args: gargs }
                        if self.is_builtin_collection(name) && name == "Vec" =>
                    {
                        let elem = gargs.first().cloned().unwrap_or(TypeArg::Type(TypeExpr {
                            kind: TypeExprKind::Named("i64".to_string()),
                            span,
                        }));
                        match method.as_str() {
                            "iter" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "Iter".to_string(),
                                    args: vec![elem],
                                },
                                span,
                            }),
                            "iter_mut" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "IterMut".to_string(),
                                    args: vec![elem],
                                },
                                span,
                            }),
                            "into_iter" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "IntoIter".to_string(),
                                    args: vec![elem],
                                },
                                span,
                            }),
                            "filter_cloned" => Some(base_ty),
                            "len" => Some(TypeExpr {
                                kind: TypeExprKind::Named("u64".to_string()),
                                span,
                            }),
                            "is_empty" => Some(TypeExpr {
                                kind: TypeExprKind::Named("bool".to_string()),
                                span,
                            }),
                            _ => self
                                .fn_ret_types
                                .get(&format!("Vec__{}", method))
                                .cloned(),
                        }
                    }
                    TypeExprKind::Generic { name, args: gargs }
                        if self.is_builtin_collection(name) && name == "Map" =>
                    {
                        let k = match gargs.first() {
                            Some(TypeArg::Type(t)) => t.clone(),
                            _ => TypeExpr {
                                kind: TypeExprKind::Named("str".to_string()),
                                span,
                            },
                        };
                        let v = match gargs.get(1) {
                            Some(TypeArg::Type(t)) => t.clone(),
                            _ => TypeExpr {
                                kind: TypeExprKind::Named("i64".to_string()),
                                span,
                            },
                        };
                        let kv = TypeArg::Type(TypeExpr {
                            kind: TypeExprKind::Tuple(vec![k.clone(), v.clone()]),
                            span,
                        });
                        match method.as_str() {
                            "keys" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "Iter".to_string(),
                                    args: vec![TypeArg::Type(k)],
                                },
                                span,
                            }),
                            "values" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "Iter".to_string(),
                                    args: vec![TypeArg::Type(v)],
                                },
                                span,
                            }),
                            "iter" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "Iter".to_string(),
                                    args: vec![kv],
                                },
                                span,
                            }),
                            "iter_mut" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "IterMut".to_string(),
                                    args: vec![kv],
                                },
                                span,
                            }),
                            "into_iter" => Some(TypeExpr {
                                kind: TypeExprKind::Generic {
                                    name: "IntoIter".to_string(),
                                    args: vec![kv],
                                },
                                span,
                            }),
                            _ => None,
                        }
                    }
                    TypeExprKind::Generic { name, .. }
                        if self.is_builtin_collection(name)
                            && matches!(name.as_str(), "Iter" | "IterMut" | "IntoIter") =>
                    {
                        match method.as_str() {
                            "filter" => Some(base_ty),
                            "any" | "all" => Some(TypeExpr {
                                kind: TypeExprKind::Named("bool".to_string()),
                                span,
                            }),
                            "count" => Some(TypeExpr {
                                kind: TypeExprKind::Named("i64".to_string()),
                                span,
                            }),
                            _ => None,
                        }
                    }
                    TypeExprKind::Named(sname) => self
                        .fn_ret_types
                        .get(&format!("{}__{}", sname, method))
                        .map(|rt| self.expand_type_alias(rt)),
                    _ => None,
                }
            }
            ExprKind::Binary { op, lhs, .. } => match op {
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge
                | BinaryOp::And
                | BinaryOp::Or => Some(TypeExpr {
                    kind: TypeExprKind::Named("bool".to_string()),
                    span,
                }),
                _ => self.quick_infer_type(lhs, env),
            },
            ExprKind::BlockExpr(b) => b
                .tail_expr
                .as_ref()
                .and_then(|t| self.quick_infer_type(t, env)),
            ExprKind::IfExpr { then_block, .. } => then_block
                .tail_expr
                .as_ref()
                .and_then(|t| self.quick_infer_type(t, env)),
            _ => None,
        }
    }

    fn renumber_block(&mut self, b: &mut Block) {
        for s in &mut b.stmts {
            match &mut s.kind {
                StmtKind::Let { init, .. } | StmtKind::LetPat { init, .. } => {
                    self.renumber_expr(init)
                }
                StmtKind::Assign { target, value } => {
                    self.renumber_expr(target);
                    self.renumber_expr(value);
                }
                StmtKind::Expr(e) => self.renumber_expr(e),
                StmtKind::If {
                    cond,
                    then_block,
                    else_block,
                } => {
                    self.renumber_expr(cond);
                    self.renumber_block(then_block);
                    if let Some(eb) = else_block {
                        self.renumber_block(eb);
                    }
                }
                StmtKind::While { cond, body } => {
                    self.renumber_expr(cond);
                    self.renumber_block(body);
                }
                StmtKind::For { iter, body, .. } => {
                    self.renumber_expr(iter);
                    self.renumber_block(body);
                }
                StmtKind::Loop { body } | StmtKind::Scope { body } => self.renumber_block(body),
                StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
                    if let Some(e) = opt {
                        self.renumber_expr(e);
                    }
                }
                StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
            }
        }
        if let Some(ref mut t) = b.tail_expr {
            self.renumber_expr(t);
        }
    }

    fn renumber_expr(&mut self, e: &mut Expr) {
        e.module_id = ModuleId::SYNTHETIC;
        e.id = self.alloc_id();
        match &mut e.kind {
            ExprKind::Unary { expr, .. }
            | ExprKind::Borrow { expr, .. }
            | ExprKind::Move(expr)
            | ExprKind::MutArg(expr)
            | ExprKind::Deref(expr)
            | ExprKind::FieldAccess { base: expr, .. }
            | ExprKind::TupleIndex { base: expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::TryOp(expr)
            | ExprKind::Await(expr) => self.renumber_expr(expr),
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
                self.renumber_expr(lhs);
                self.renumber_expr(rhs);
            }
            ExprKind::Call { args, .. }
            | ExprKind::PathCall { args, .. }
            | ExprKind::SimdAssociatedCall { args, .. }
            | ExprKind::ArrayLit(args)
            | ExprKind::Tuple(args)
            | ExprKind::StringInterp { exprs: args, .. } => {
                for a in args {
                    self.renumber_expr(a);
                }
            }
            ExprKind::CallExpr { callee, args } => {
                self.renumber_expr(callee);
                for a in args {
                    self.renumber_expr(a);
                }
            }
            ExprKind::MethodCall { receiver, args, .. } => {
                self.renumber_expr(receiver);
                for a in args {
                    self.renumber_expr(a);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    self.renumber_expr(v);
                }
            }
            ExprKind::EnumVariant { fields, .. } => match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for x in es {
                        self.renumber_expr(x);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, v) in fs {
                        self.renumber_expr(v);
                    }
                }
            },
            ExprKind::Match { scrutinee, arms } => {
                self.renumber_expr(scrutinee);
                for a in arms {
                    if let Some(ref mut g) = a.guard {
                        self.renumber_expr(g);
                    }
                    self.renumber_expr(&mut a.body);
                }
            }
            ExprKind::Closure { body, .. } => self.renumber_expr(body),
            ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) | ExprKind::LoopExpr(b) => {
                self.renumber_block(b)
            }
            ExprKind::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                self.renumber_block(try_block);
                self.renumber_block(catch_block);
            }
            ExprKind::Provide { bindings, body } => {
                for (_, ex) in bindings {
                    self.renumber_expr(ex);
                }
                self.renumber_block(body);
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                self.renumber_expr(cond);
                self.renumber_block(then_block);
                if let Some(eb) = else_branch {
                    self.renumber_expr(eb);
                }
            }
            ExprKind::ArrayRepeat { value, .. } => self.renumber_expr(value),
            _ => {}
        }
    }
}

fn base_type_name(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Named(n) | TypeExprKind::Generic { name: n, .. } => n.clone(),
        _ => mangle_type_expr(ty),
    }
}

fn subst_type_expr(ty: &TypeExpr, subst: &HashMap<String, TypeExpr>) -> TypeExpr {
    match &ty.kind {
        TypeExprKind::Named(n) => {
            if let Some(rep) = subst.get(n) {
                TypeExpr {
                    kind: rep.kind.clone(),
                    span: ty.span,
                }
            } else {
                ty.clone()
            }
        }
        TypeExprKind::Generic { name, args } => TypeExpr {
            kind: TypeExprKind::Generic {
                name: name.clone(),
                args: args
                    .iter()
                    .map(|a| match a {
                        TypeArg::Type(t) => TypeArg::Type(subst_type_expr(t, subst)),
                        TypeArg::ConstInt(n) => TypeArg::ConstInt(*n),
                    })
                    .collect(),
            },
            span: ty.span,
        },
        TypeExprKind::Ref { mutable, inner } => TypeExpr {
            kind: TypeExprKind::Ref {
                mutable: *mutable,
                inner: Box::new(subst_type_expr(inner, subst)),
            },
            span: ty.span,
        },
        TypeExprKind::RawPtr { mutable, inner } => TypeExpr {
            kind: TypeExprKind::RawPtr {
                mutable: *mutable,
                inner: Box::new(subst_type_expr(inner, subst)),
            },
            span: ty.span,
        },
        TypeExprKind::Box(inner) => TypeExpr {
            kind: TypeExprKind::Box(Box::new(subst_type_expr(inner, subst))),
            span: ty.span,
        },
        TypeExprKind::Array { elem, len } => TypeExpr {
            kind: TypeExprKind::Array {
                elem: Box::new(subst_type_expr(elem, subst)),
                len: *len,
            },
            span: ty.span,
        },
        TypeExprKind::Simd { elem, lanes } => TypeExpr {
            kind: TypeExprKind::Simd {
                elem: Box::new(subst_type_expr(elem, subst)),
                lanes: *lanes,
            },
            span: ty.span,
        },
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => TypeExpr {
            kind: TypeExprKind::FnPtr {
                params: params.iter().map(|p| subst_type_expr(p, subst)).collect(),
                ret: ret.as_ref().map(|r| Box::new(subst_type_expr(r, subst))),
                is_unsafe: *is_unsafe,
            },
            span: ty.span,
        },
        TypeExprKind::Tuple(elems) => TypeExpr {
            kind: TypeExprKind::Tuple(elems.iter().map(|e| subst_type_expr(e, subst)).collect()),
            span: ty.span,
        },
        TypeExprKind::Slice(inner) => TypeExpr {
            kind: TypeExprKind::Slice(Box::new(subst_type_expr(inner, subst))),
            span: ty.span,
        },
        TypeExprKind::Path(_) | TypeExprKind::Unit | TypeExprKind::Error => ty.clone(),
    }
}

fn subst_fn_def(f: &FnDef, subst: &HashMap<String, TypeExpr>) -> FnDef {
    FnDef {
        visibility: f.visibility,
        attrs: f.attrs.clone(),
        is_unsafe: f.is_unsafe,
        is_async: f.is_async,
        is_const: f.is_const,
        name: f.name.clone(),
        generics: f.generics.clone(),
        params: f
            .params
            .iter()
            .map(|p| Param {
                name: p.name.clone(),
                mutable: p.mutable,
                mode: p.mode,
                ty: subst_type_expr(&p.ty, subst),
                span: p.span,
            })
            .collect(),
        return_type: f.return_type.as_ref().map(|r| subst_type_expr(r, subst)),
        fails: f.fails.iter().map(|t| subst_type_expr(t, subst)).collect(),
        needs: f.needs.clone(),
        where_bounds: f.where_bounds.clone(),
        body: subst_block(&f.body, subst),
        span: f.span,
    }
}

fn subst_block(b: &Block, subst: &HashMap<String, TypeExpr>) -> Block {
    Block {
        stmts: b
            .stmts
            .iter()
            .map(|s| Stmt {
                kind: match &s.kind {
                    StmtKind::Let {
                        name,
                        mutable,
                        ty,
                        init,
                    } => StmtKind::Let {
                        name: name.clone(),
                        mutable: *mutable,
                        ty: ty.as_ref().map(|t| subst_type_expr(t, subst)),
                        init: subst_expr(init, subst),
                    },
                    StmtKind::LetPat { pat, ty, init } => StmtKind::LetPat {
                        pat: pat.clone(),
                        ty: ty.as_ref().map(|t| subst_type_expr(t, subst)),
                        init: subst_expr(init, subst),
                    },
                    StmtKind::Assign { target, value } => StmtKind::Assign {
                        target: subst_expr(target, subst),
                        value: subst_expr(value, subst),
                    },
                    StmtKind::Expr(e) => StmtKind::Expr(subst_expr(e, subst)),
                    StmtKind::If {
                        cond,
                        then_block,
                        else_block,
                    } => StmtKind::If {
                        cond: subst_expr(cond, subst),
                        then_block: subst_block(then_block, subst),
                        else_block: else_block.as_ref().map(|eb| subst_block(eb, subst)),
                    },
                    StmtKind::While { cond, body } => StmtKind::While {
                        cond: subst_expr(cond, subst),
                        body: subst_block(body, subst),
                    },
                    StmtKind::For { pat, iter, body } => StmtKind::For {
                        pat: pat.clone(),
                        iter: subst_expr(iter, subst),
                        body: subst_block(body, subst),
                    },
                    StmtKind::Loop { body } => StmtKind::Loop {
                        body: subst_block(body, subst),
                    },
                    StmtKind::Scope { body } => StmtKind::Scope {
                        body: subst_block(body, subst),
                    },
                    StmtKind::Return(opt) => {
                        StmtKind::Return(opt.as_ref().map(|e| subst_expr(e, subst)))
                    }
                    StmtKind::BreakVal(opt) => {
                        StmtKind::BreakVal(opt.as_ref().map(|e| subst_expr(e, subst)))
                    }
                    other => other.clone(),
                },
                span: s.span,
            })
            .collect(),
        tail_expr: b.tail_expr.as_ref().map(|t| Box::new(subst_expr(t, subst))),
        span: b.span,
    }
}

fn subst_expr(e: &Expr, subst: &HashMap<String, TypeExpr>) -> Expr {
    let kind = match &e.kind {
        ExprKind::Unary { op, expr } => ExprKind::Unary {
            op: *op,
            expr: Box::new(subst_expr(expr, subst)),
        },
        ExprKind::Binary { op, lhs, rhs } => ExprKind::Binary {
            op: *op,
            lhs: Box::new(subst_expr(lhs, subst)),
            rhs: Box::new(subst_expr(rhs, subst)),
        },
        ExprKind::Borrow { mutable, expr } => ExprKind::Borrow {
            mutable: *mutable,
            expr: Box::new(subst_expr(expr, subst)),
        },
        ExprKind::Move(inner) => ExprKind::Move(Box::new(subst_expr(inner, subst))),
        ExprKind::MutArg(inner) => ExprKind::MutArg(Box::new(subst_expr(inner, subst))),
        ExprKind::Deref(inner) => ExprKind::Deref(Box::new(subst_expr(inner, subst))),
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => ExprKind::Call {
            callee: callee.clone(),
            type_args: type_args
                .iter()
                .map(|t| subst_type_expr(t, subst))
                .collect(),
            args: args.iter().map(|a| subst_expr(a, subst)).collect(),
        },
        ExprKind::CallExpr { callee, args } => ExprKind::CallExpr {
            callee: Box::new(subst_expr(callee, subst)),
            args: args.iter().map(|a| subst_expr(a, subst)).collect(),
        },
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => ExprKind::MethodCall {
            receiver: Box::new(subst_expr(receiver, subst)),
            method: method.clone(),
            args: args.iter().map(|a| subst_expr(a, subst)).collect(),
        },
        ExprKind::PathCall {
            path,
            type_args,
            args,
        } => ExprKind::PathCall {
            path: path.clone(),
            type_args: type_args
                .iter()
                .map(|a| match a {
                    TypeArg::Type(t) => TypeArg::Type(subst_type_expr(t, subst)),
                    TypeArg::ConstInt(n) => TypeArg::ConstInt(*n),
                })
                .collect(),
            args: args.iter().map(|a| subst_expr(a, subst)).collect(),
        },
        ExprKind::StructLit {
            name,
            type_args,
            fields,
        } => {
            let new_name = if let Some(rep) = subst.get(name) {
                mangle_type_expr(rep)
            } else {
                name.clone()
            };
            ExprKind::StructLit {
                name: new_name,
                type_args: type_args
                    .iter()
                    .map(|t| subst_type_expr(t, subst))
                    .collect(),
                fields: fields
                    .iter()
                    .map(|(k, v)| (k.clone(), subst_expr(v, subst)))
                    .collect(),
            }
        }
        ExprKind::EnumVariant {
            enum_name,
            variant,
            fields,
        } => {
            let new_enum = enum_name.as_ref().map(|en| {
                if let Some(rep) = subst.get(en) {
                    mangle_type_expr(rep)
                } else {
                    en.clone()
                }
            });
            ExprKind::EnumVariant {
                enum_name: new_enum,
                variant: variant.clone(),
                fields: match fields {
                    EnumVariantInit::Unit => EnumVariantInit::Unit,
                    EnumVariantInit::Tuple(es) => {
                        EnumVariantInit::Tuple(es.iter().map(|x| subst_expr(x, subst)).collect())
                    }
                    EnumVariantInit::Struct(fs) => EnumVariantInit::Struct(
                        fs.iter()
                            .map(|(k, v)| (k.clone(), subst_expr(v, subst)))
                            .collect(),
                    ),
                },
            }
        }
        ExprKind::Match { scrutinee, arms } => ExprKind::Match {
            scrutinee: Box::new(subst_expr(scrutinee, subst)),
            arms: arms
                .iter()
                .map(|a| MatchArm {
                    pat: a.pat.clone(),
                    guard: a.guard.as_ref().map(|g| subst_expr(g, subst)),
                    body: subst_expr(&a.body, subst),
                    span: a.span,
                })
                .collect(),
        },
        ExprKind::TryOp(inner) => ExprKind::TryOp(Box::new(subst_expr(inner, subst))),
        ExprKind::Closure {
            params,
            body,
        } => ExprKind::Closure {
            params: params
                .iter()
                .map(|(n, opt_t)| (n.clone(), opt_t.as_ref().map(|t| subst_type_expr(t, subst))))
                .collect(),
            body: Box::new(subst_expr(body, subst)),
        },
        ExprKind::BlockExpr(b) => ExprKind::BlockExpr(subst_block(b, subst)),
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => ExprKind::IfExpr {
            cond: Box::new(subst_expr(cond, subst)),
            then_block: subst_block(then_block, subst),
            else_branch: else_branch.as_ref().map(|eb| Box::new(subst_expr(eb, subst))),
        },
        ExprKind::FieldAccess { base, field } => ExprKind::FieldAccess {
            base: Box::new(subst_expr(base, subst)),
            field: field.clone(),
        },
        ExprKind::ArrayLit(es) => {
            ExprKind::ArrayLit(es.iter().map(|x| subst_expr(x, subst)).collect())
        }
        ExprKind::ArrayRepeat { value, len } => ExprKind::ArrayRepeat {
            value: Box::new(subst_expr(value, subst)),
            len: *len,
        },
        ExprKind::Index { base, index } => ExprKind::Index {
            base: Box::new(subst_expr(base, subst)),
            index: Box::new(subst_expr(index, subst)),
        },
        ExprKind::Cast { expr, ty } => ExprKind::Cast {
            expr: Box::new(subst_expr(expr, subst)),
            ty: subst_type_expr(ty, subst),
        },
        ExprKind::Tuple(es) => ExprKind::Tuple(es.iter().map(|x| subst_expr(x, subst)).collect()),
        ExprKind::TupleIndex { base, index } => ExprKind::TupleIndex {
            base: Box::new(subst_expr(base, subst)),
            index: *index,
        },
        ExprKind::Range {
            start,
            end,
            inclusive,
        } => ExprKind::Range {
            start: Box::new(subst_expr(start, subst)),
            end: Box::new(subst_expr(end, subst)),
            inclusive: *inclusive,
        },
        ExprKind::StringInterp { parts, exprs } => ExprKind::StringInterp {
            parts: parts.clone(),
            exprs: exprs.iter().map(|x| subst_expr(x, subst)).collect(),
        },
        ExprKind::LoopExpr(b) => ExprKind::LoopExpr(subst_block(b, subst)),
        ExprKind::TryCatch {
            try_block,
            catch_pat,
            catch_block,
        } => ExprKind::TryCatch {
            try_block: subst_block(try_block, subst),
            catch_pat: catch_pat.clone(),
            catch_block: subst_block(catch_block, subst),
        },
        ExprKind::Provide { bindings, body } => ExprKind::Provide {
            bindings: bindings
                .iter()
                .map(|(p, ex)| (p.clone(), subst_expr(ex, subst)))
                .collect(),
            body: subst_block(body, subst),
        },
        ExprKind::UnsafeBlock(b) => ExprKind::UnsafeBlock(subst_block(b, subst)),
        ExprKind::Await(inner) => ExprKind::Await(Box::new(subst_expr(inner, subst))),
        other => other.clone(),
    };
    Expr {
        module_id: e.module_id,
        id: e.id,
        kind,
        span: e.span,
    }
}

fn collect_free_vars(
    e: &Expr,
    bound: &HashSet<String>,
    outer_env: &HashMap<String, TypeExpr>,
    out: &mut Vec<String>,
) {
    match &e.kind {
        ExprKind::Ident(n) => {
            if !bound.contains(n) && outer_env.contains_key(n) && !out.contains(n) {
                out.push(n.clone());
            }
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Borrow { expr, .. }
        | ExprKind::Move(expr)
        | ExprKind::MutArg(expr)
        | ExprKind::Deref(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::TupleIndex { base: expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::TryOp(expr)
        | ExprKind::Await(expr) => collect_free_vars(expr, bound, outer_env, out),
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
            collect_free_vars(lhs, bound, outer_env, out);
            collect_free_vars(rhs, bound, outer_env, out);
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::ArrayLit(args)
        | ExprKind::Tuple(args)
        | ExprKind::StringInterp { exprs: args, .. } => {
            for a in args {
                collect_free_vars(a, bound, outer_env, out);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_free_vars(callee, bound, outer_env, out);
            for a in args {
                collect_free_vars(a, bound, outer_env, out);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_free_vars(receiver, bound, outer_env, out);
            for a in args {
                collect_free_vars(a, bound, outer_env, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_free_vars(v, bound, outer_env, out);
            }
        }
        ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) | ExprKind::LoopExpr(b) => {
            collect_free_vars_block(b, bound, outer_env, out);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_free_vars_block(try_block, bound, outer_env, out);
            collect_free_vars_block(catch_block, bound, outer_env, out);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, ex) in bindings {
                collect_free_vars(ex, bound, outer_env, out);
            }
            collect_free_vars_block(body, bound, outer_env, out);
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_free_vars(cond, bound, outer_env, out);
            collect_free_vars_block(then_block, bound, outer_env, out);
            if let Some(eb) = else_branch {
                collect_free_vars(eb, bound, outer_env, out);
            }
        }
        _ => {}
    }
}

fn collect_free_vars_block(
    b: &Block,
    bound: &HashSet<String>,
    outer_env: &HashMap<String, TypeExpr>,
    out: &mut Vec<String>,
) {
    let mut inner_bound = bound.clone();
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Let { name, init, .. } => {
                collect_free_vars(init, &inner_bound, outer_env, out);
                inner_bound.insert(name.clone());
            }
            StmtKind::LetPat { init, .. } => {
                collect_free_vars(init, &inner_bound, outer_env, out);
            }
            StmtKind::Assign { target, value } => {
                collect_free_vars(target, &inner_bound, outer_env, out);
                collect_free_vars(value, &inner_bound, outer_env, out);
            }
            StmtKind::Expr(ex) => collect_free_vars(ex, &inner_bound, outer_env, out),
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                collect_free_vars(cond, &inner_bound, outer_env, out);
                collect_free_vars_block(then_block, &inner_bound, outer_env, out);
                if let Some(eb) = else_block {
                    collect_free_vars_block(eb, &inner_bound, outer_env, out);
                }
            }
            StmtKind::While { cond, body } => {
                collect_free_vars(cond, &inner_bound, outer_env, out);
                collect_free_vars_block(body, &inner_bound, outer_env, out);
            }
            StmtKind::For { iter, body, .. } => {
                collect_free_vars(iter, &inner_bound, outer_env, out);
                collect_free_vars_block(body, &inner_bound, outer_env, out);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                collect_free_vars_block(body, &inner_bound, outer_env, out);
            }
            StmtKind::Return(Some(ex)) | StmtKind::BreakVal(Some(ex)) => {
                collect_free_vars(ex, &inner_bound, outer_env, out)
            }
            _ => {}
        }
    }
    if let Some(ref t) = b.tail_expr {
        collect_free_vars(t, &inner_bound, outer_env, out);
    }
}

fn rewrite_captured_idents(e: &mut Expr, captures: &HashSet<String>) {
    let span = e.span;
    match &mut e.kind {
        ExprKind::Ident(n) if captures.contains(n) => {
            let field = n.clone();
            e.kind = ExprKind::FieldAccess {
                base: Box::new(Expr {
                    module_id: ModuleId::SYNTHETIC,
                    id: LocalExprId(0),
                    kind: ExprKind::Ident("__env".to_string()),
                    span,
                }),
                field,
            };
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Borrow { expr, .. }
        | ExprKind::Move(expr)
        | ExprKind::MutArg(expr)
        | ExprKind::Deref(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::TupleIndex { base: expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::TryOp(expr)
        | ExprKind::Await(expr) => rewrite_captured_idents(expr, captures),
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
            rewrite_captured_idents(lhs, captures);
            rewrite_captured_idents(rhs, captures);
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::ArrayLit(args)
        | ExprKind::Tuple(args)
        | ExprKind::StringInterp { exprs: args, .. } => {
            for a in args {
                rewrite_captured_idents(a, captures);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            rewrite_captured_idents(callee, captures);
            for a in args {
                rewrite_captured_idents(a, captures);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            rewrite_captured_idents(receiver, captures);
            for a in args {
                rewrite_captured_idents(a, captures);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                rewrite_captured_idents(v, captures);
            }
        }
        ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) | ExprKind::LoopExpr(b) => {
            rewrite_captured_idents_block(b, captures);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            rewrite_captured_idents_block(try_block, captures);
            rewrite_captured_idents_block(catch_block, captures);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, ex) in bindings {
                rewrite_captured_idents(ex, captures);
            }
            rewrite_captured_idents_block(body, captures);
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            rewrite_captured_idents(cond, captures);
            rewrite_captured_idents_block(then_block, captures);
            if let Some(eb) = else_branch {
                rewrite_captured_idents(eb, captures);
            }
        }
        _ => {}
    }
}

fn rewrite_captured_idents_block(b: &mut Block, captures: &HashSet<String>) {
    for s in &mut b.stmts {
        match &mut s.kind {
            StmtKind::Let { init, .. } | StmtKind::LetPat { init, .. } => {
                rewrite_captured_idents(init, captures)
            }
            StmtKind::Assign { target, value } => {
                rewrite_captured_idents(target, captures);
                rewrite_captured_idents(value, captures);
            }
            StmtKind::Expr(ex) => rewrite_captured_idents(ex, captures),
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                rewrite_captured_idents(cond, captures);
                rewrite_captured_idents_block(then_block, captures);
                if let Some(eb) = else_block {
                    rewrite_captured_idents_block(eb, captures);
                }
            }
            StmtKind::While { cond, body } => {
                rewrite_captured_idents(cond, captures);
                rewrite_captured_idents_block(body, captures);
            }
            StmtKind::For { iter, body, .. } => {
                rewrite_captured_idents(iter, captures);
                rewrite_captured_idents_block(body, captures);
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                rewrite_captured_idents_block(body, captures);
            }
            StmtKind::Return(Some(ex)) | StmtKind::BreakVal(Some(ex)) => {
                rewrite_captured_idents(ex, captures)
            }
            _ => {}
        }
    }
    if let Some(ref mut t) = b.tail_expr {
        rewrite_captured_idents(t, captures);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sp() -> Span {
        Span::new(0, 0)
    }

    fn named_ty(name: &str) -> TypeExpr {
        TypeExpr {
            kind: TypeExprKind::Named(name.to_string()),
            span: sp(),
        }
    }

    fn generic_ty(name: &str, args: Vec<TypeExpr>) -> TypeExpr {
        TypeExpr {
            kind: TypeExprKind::Generic {
                name: name.to_string(),
                args: args.into_iter().map(TypeArg::Type).collect(),
            },
            span: sp(),
        }
    }

    fn expr(id: u32, kind: ExprKind) -> Expr {
        Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(id),
            kind,
            span: sp(),
        }
    }

    fn block(stmts: Vec<Stmt>, tail_expr: Option<Expr>) -> Block {
        Block {
            stmts,
            tail_expr: tail_expr.map(Box::new),
            span: sp(),
        }
    }

    fn simple_fn(
        name: &str,
        generics: Vec<GenericParam>,
        params: Vec<Param>,
        return_type: Option<TypeExpr>,
        fails: Vec<TypeExpr>,
        needs: Vec<Vec<String>>,
        body: Block,
    ) -> FnDef {
        FnDef {
            attrs: Vec::new(),
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            name: name.to_string(),
            generics,
            params,
            return_type,
            fails,
            needs,
            where_bounds: Vec::new(),
            body,
            span: sp(),
        }
    }

    fn param(name: &str, ty: TypeExpr) -> Param {
        Param {
            name: name.to_string(),
            mutable: false,
            mode: ParamMode::Borrow,
            ty,
            span: sp(),
        }
    }

    fn type_param(name: &str, bounds: Vec<Vec<String>>) -> GenericParam {
        GenericParam::Type {
            name: name.to_string(),
            bounds,
            span: sp(),
        }
    }

    #[test]
    fn program_needs_lowering_not_gated_by_effects_aliases_fails_needs_or_collections() {
        let generic_id = Item::Function(simple_fn(
            "id",
            vec![type_param("T", vec![])],
            vec![param("x", named_ty("T"))],
            Some(named_ty("T")),
            vec![],
            vec![],
            block(vec![], Some(expr(1, ExprKind::Ident("x".to_string())))),
        ));

        let with_effect = Program {
            items: vec![
                Item::Effect(EffectDef {
                    visibility: Visibility::Pub,
                    name: "Logger".to_string(),
                    generics: vec![],
                    operations: vec![],
                    span: sp(),
                }),
                generic_id.clone(),
            ],
        };
        assert!(program_needs_lowering(&with_effect));

        let with_alias = Program {
            items: vec![
                Item::TypeAlias(TypeAliasDef {
                    visibility: Visibility::Private,
                    name: "Num".to_string(),
                    generics: vec![],
                    ty: named_ty("i64"),
                    span: sp(),
                }),
                generic_id.clone(),
            ],
        };
        assert!(program_needs_lowering(&with_alias));

        let with_fails_needs_vec = Program {
            items: vec![
                Item::Function(simple_fn(
                    "work",
                    vec![],
                    vec![param("items", generic_ty("Vec", vec![named_ty("i64")]))],
                    Some(named_ty("i64")),
                    vec![named_ty("IoErr")],
                    vec![vec!["Logger".to_string()]],
                    block(vec![], Some(expr(2, ExprKind::IntLit(0)))),
                )),
                generic_id,
            ],
        };
        assert!(program_needs_lowering(&with_fails_needs_vec));

        // Plain program with builtin Vec<i64> and no high-level constructs does not need lowering.
        let plain_vec = Program {
            items: vec![Item::Function(simple_fn(
                "plain",
                vec![],
                vec![param("items", generic_ty("Vec", vec![named_ty("i64")]))],
                Some(named_ty("i64")),
                vec![],
                vec![],
                block(vec![], Some(expr(3, ExprKind::IntLit(1)))),
            ))],
        };
        assert!(!program_needs_lowering(&plain_vec));

        // User-defined struct Vec<T> shadows builtin Vec and DOES need lowering.
        let shadowed_vec = Program {
            items: vec![
                Item::Struct(StructDef {
                    visibility: Visibility::Private,
                    name: "Vec".to_string(),
                    generics: vec![type_param("T", vec![])],
                    attrs: StructAttrs::default(),
                    kind: StructKind::Named,
                    fields: vec![FieldDef {
                        visibility: Visibility::Private,
                        name: "val".to_string(),
                        ty: named_ty("T"),
                        span: sp(),
                    }],
                    span: sp(),
                }),
                Item::Function(simple_fn(
                    "use_user_vec",
                    vec![],
                    vec![param("v", generic_ty("Vec", vec![named_ty("i64")]))],
                    Some(named_ty("i64")),
                    vec![],
                    vec![],
                    block(vec![], Some(expr(4, ExprKind::IntLit(0)))),
                )),
            ],
        };
        assert!(program_needs_lowering(&shadowed_vec));
    }

    #[test]
    fn preserves_builtin_collections_while_rewriting_inner_generics() {
        let program = Program {
            items: vec![
                Item::Struct(StructDef {
                    visibility: Visibility::Private,
                    name: "Boxed".to_string(),
                    generics: vec![type_param("T", vec![])],
                    attrs: StructAttrs::default(),
                    kind: StructKind::Named,
                    fields: vec![FieldDef {
                        visibility: Visibility::Private,
                        name: "val".to_string(),
                        ty: named_ty("T"),
                        span: sp(),
                    }],
                    span: sp(),
                }),
                Item::Function(simple_fn(
                    "take_vec",
                    vec![],
                    vec![param(
                        "xs",
                        generic_ty("Vec", vec![generic_ty("Boxed", vec![named_ty("i64")])]),
                    )],
                    Some(named_ty("i64")),
                    vec![],
                    vec![],
                    block(vec![], Some(expr(1, ExprKind::IntLit(0)))),
                )),
            ],
        };

        let (lowered, errs) = lower_high_level_program(&program);
        assert!(errs.is_empty(), "unexpected errors: {:?}", errs);

        let has_boxed_i64 = lowered
            .items
            .iter()
            .any(|i| matches!(i, Item::Struct(s) if s.name == "Boxed__i64"));
        assert!(has_boxed_i64, "expected Boxed__i64 to be instantiated");

        let take_vec = lowered
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "take_vec" => Some(f),
                _ => None,
            })
            .expect("take_vec function");
        assert_eq!(
            take_vec.params[0].ty.kind,
            TypeExprKind::Generic {
                name: "Vec".to_string(),
                args: vec![TypeArg::Type(named_ty("Boxed__i64"))],
            }
        );
    }

    #[test]
    fn preserves_effects_and_effect_path_calls_and_rewrites_op_types() {
        let program = Program {
            items: vec![
                Item::Struct(StructDef {
                    visibility: Visibility::Private,
                    name: "Wrap".to_string(),
                    generics: vec![type_param("T", vec![])],
                    attrs: StructAttrs::default(),
                    kind: StructKind::Named,
                    fields: vec![FieldDef {
                        visibility: Visibility::Private,
                        name: "v".to_string(),
                        ty: named_ty("T"),
                        span: sp(),
                    }],
                    span: sp(),
                }),
                Item::Effect(EffectDef {
                    visibility: Visibility::Pub,
                    name: "Store".to_string(),
                    generics: vec![],
                    operations: vec![FnSigDef {
                        attrs: vec![],
                        visibility: Visibility::Pub,
                        is_unsafe: false,
                        is_async: false,
                        is_const: false,
                        name: "get".to_string(),
                        generics: vec![],
                        params: vec![param("w", generic_ty("Wrap", vec![named_ty("i64")]))],
                        return_type: Some(named_ty("i64")),
                        fails: vec![],
                        needs: vec![],
                        where_bounds: vec![],
                        span: sp(),
                    }],
                    span: sp(),
                }),
                Item::Function(simple_fn(
                    "caller",
                    vec![],
                    vec![param("w", generic_ty("Wrap", vec![named_ty("i64")]))],
                    Some(named_ty("i64")),
                    vec![generic_ty("Wrap", vec![named_ty("bool")])],
                    vec![vec!["Store".to_string()]],
                    block(
                        vec![],
                        Some(expr(
                            1,
                            ExprKind::PathCall {
                                path: vec!["Store".to_string(), "get".to_string()],
                                type_args: vec![],
                                args: vec![expr(2, ExprKind::Ident("w".to_string()))],
                            },
                        )),
                    ),
                )),
            ],
        };

        let (lowered, errs) = lower_high_level_program(&program);
        assert!(errs.is_empty(), "unexpected errors: {:?}", errs);

        let eff = lowered
            .items
            .iter()
            .find_map(|i| match i {
                Item::Effect(e) if e.name == "Store" => Some(e),
                _ => None,
            })
            .expect("Store effect preserved");
        assert_eq!(
            eff.operations[0].params[0].ty.kind,
            TypeExprKind::Named("Wrap__i64".to_string())
        );

        let caller = lowered
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "caller" => Some(f),
                _ => None,
            })
            .expect("caller preserved");
        assert_eq!(caller.needs, vec![vec!["Store".to_string()]]);
        assert_eq!(
            caller.fails[0].kind,
            TypeExprKind::Named("Wrap__bool".to_string())
        );
        assert!(matches!(
            caller.body.tail_expr.as_deref().map(|e| &e.kind),
            Some(ExprKind::PathCall { path, .. }) if path == &vec!["Store".to_string(), "get".to_string()]
        ));
    }

    #[test]
    fn expands_concrete_generic_and_cyclic_type_aliases_deterministically() {
        let program = Program {
            items: vec![
                Item::TypeAlias(TypeAliasDef {
                    visibility: Visibility::Private,
                    name: "CycleA".to_string(),
                    generics: vec![],
                    ty: named_ty("CycleB"),
                    span: sp(),
                }),
                Item::TypeAlias(TypeAliasDef {
                    visibility: Visibility::Private,
                    name: "CycleB".to_string(),
                    generics: vec![],
                    ty: named_ty("CycleA"),
                    span: sp(),
                }),
                Item::TypeAlias(TypeAliasDef {
                    visibility: Visibility::Private,
                    name: "Num".to_string(),
                    generics: vec![],
                    ty: named_ty("i64"),
                    span: sp(),
                }),
                Item::Struct(StructDef {
                    visibility: Visibility::Private,
                    name: "Pair".to_string(),
                    generics: vec![type_param("A", vec![]), type_param("B", vec![])],
                    attrs: StructAttrs::default(),
                    kind: StructKind::Named,
                    fields: vec![
                        FieldDef {
                            visibility: Visibility::Private,
                            name: "first".to_string(),
                            ty: named_ty("A"),
                            span: sp(),
                        },
                        FieldDef {
                            visibility: Visibility::Private,
                            name: "second".to_string(),
                            ty: named_ty("B"),
                            span: sp(),
                        },
                    ],
                    span: sp(),
                }),
                Item::TypeAlias(TypeAliasDef {
                    visibility: Visibility::Private,
                    name: "SamePair".to_string(),
                    generics: vec![type_param("T", vec![])],
                    ty: generic_ty("Pair", vec![named_ty("T"), named_ty("T")]),
                    span: sp(),
                }),
                Item::Function(simple_fn(
                    "use_aliases",
                    vec![],
                    vec![param("p", generic_ty("SamePair", vec![named_ty("Num")]))],
                    Some(named_ty("Num")),
                    vec![],
                    vec![],
                    block(vec![], Some(expr(1, ExprKind::IntLit(0)))),
                )),
            ],
        };

        let (lowered, errs) = lower_high_level_program(&program);
        assert!(errs.is_empty(), "unexpected errors: {:?}", errs);
        assert!(lowered
            .items
            .iter()
            .any(|i| matches!(i, Item::Struct(s) if s.name == "Pair__i64__i64")));
        let f = lowered
            .items
            .iter()
            .find_map(|i| match i {
                Item::Function(f) if f.name == "use_aliases" => Some(f),
                _ => None,
            })
            .expect("use_aliases");
        assert_eq!(
            f.params[0].ty.kind,
            TypeExprKind::Named("Pair__i64__i64".to_string())
        );
        assert_eq!(
            f.return_type.as_ref().map(|t| &t.kind),
            Some(&TypeExprKind::Named("i64".to_string()))
        );
    }

    #[test]
    fn traverses_provide_try_catch_loops_tuples_ranges_interp_move_and_mut_arg() {
        let closure = expr(
            10,
            ExprKind::Closure {
                params: vec![("x".to_string(), Some(named_ty("i64")))],
                body: Box::new(expr(11, ExprKind::Ident("x".to_string()))),
            },
        );
        let body = block(
            vec![
                Stmt {
                    kind: StmtKind::For {
                        pat: Pattern {
                            kind: PatternKind::Wildcard,
                            span: sp(),
                        },
                        iter: expr(
                            20,
                            ExprKind::Range {
                                start: Box::new(expr(21, ExprKind::IntLit(0))),
                                end: Box::new(expr(22, ExprKind::IntLit(3))),
                                inclusive: false,
                            },
                        ),
                        body: block(
                            vec![Stmt {
                                kind: StmtKind::Loop {
                                    body: block(
                                        vec![Stmt {
                                            kind: StmtKind::BreakVal(Some(expr(
                                                23,
                                                ExprKind::Move(Box::new(expr(
                                                    24,
                                                    ExprKind::MutArg(Box::new(expr(
                                                        25,
                                                        ExprKind::TupleIndex {
                                                            base: Box::new(expr(
                                                                26,
                                                                ExprKind::Tuple(vec![
                                                                    expr(27, ExprKind::IntLit(1)),
                                                                    expr(
                                                                        28,
                                                                        ExprKind::StringInterp {
                                                                            parts: vec![
                                                                                "".to_string(),
                                                                                "".to_string(),
                                                                            ],
                                                                            exprs: vec![expr(
                                                                                29,
                                                                                ExprKind::IntLit(2),
                                                                            )],
                                                                        },
                                                                    ),
                                                                ]),
                                                            )),
                                                            index: 0,
                                                        },
                                                    ))),
                                                ))),
                                            ))),
                                            span: sp(),
                                        }],
                                        None,
                                    ),
                                },
                                span: sp(),
                            }],
                            None,
                        ),
                    },
                    span: sp(),
                },
                Stmt {
                    kind: StmtKind::Expr(expr(
                        30,
                        ExprKind::Provide {
                            bindings: vec![(
                                vec!["Logger".to_string()],
                                expr(31, ExprKind::IntLit(0)),
                            )],
                            body: block(
                                vec![Stmt {
                                    kind: StmtKind::Expr(expr(
                                        32,
                                        ExprKind::TryCatch {
                                            try_block: block(
                                                vec![Stmt {
                                                    kind: StmtKind::Expr(expr(
                                                        33,
                                                        ExprKind::LoopExpr(block(
                                                            vec![Stmt {
                                                                kind: StmtKind::Expr(closure),
                                                                span: sp(),
                                                            }],
                                                            None,
                                                        )),
                                                    )),
                                                    span: sp(),
                                                }],
                                                None,
                                            ),
                                            catch_pat: Pattern {
                                                kind: PatternKind::Wildcard,
                                                span: sp(),
                                            },
                                            catch_block: block(vec![], None),
                                        },
                                    )),
                                    span: sp(),
                                }],
                                None,
                            ),
                        },
                    )),
                    span: sp(),
                },
            ],
            Some(expr(40, ExprKind::IntLit(0))),
        );

        let program = Program {
            items: vec![Item::Function(simple_fn(
                "nested",
                vec![],
                vec![],
                Some(named_ty("i64")),
                vec![],
                vec![],
                body,
            ))],
        };

        assert!(program_needs_lowering(&program));
        let (lowered, errs) = lower_high_level_program(&program);
        assert!(errs.is_empty(), "unexpected errors: {:?}", errs);
        assert!(
            lowered
                .items
                .iter()
                .any(|i| matches!(i, Item::Function(f) if f.name == "__closure_0")),
            "expected closure nested inside Provide/TryCatch/LoopExpr to be lowered"
        );
    }
}
