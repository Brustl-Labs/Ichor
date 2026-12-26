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
        TypeExprKind::FnPtr { params, ret } => {
            let mut s = "fn".to_string();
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

/// Returns `true` if `program` contains any high-level constructs that require lowering
/// (enums, traits, impls, inline mods, generics, closures, path calls, method calls, match, try, if/block exprs).
pub fn program_needs_lowering(program: &Program) -> bool {
    // Programs using normative spec effects/type-aliases/fails/needs or builtin generic collections
    // (`Vec`, `Map`, `Set`, `Iter`, `IterMut`, `IntoIter` not defined as user structs) are checked
    // directly by ichor-typeck.
    let defined_structs: HashSet<&str> = program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Struct(s) => Some(s.name.as_str()),
            _ => None,
        })
        .collect();
    if program.items.iter().any(|item| {
        matches!(item, Item::TypeAlias(_))
            || matches!(item, Item::Function(f) if
                f.params.iter().any(|p| type_uses_builtin_collection(&p.ty, &defined_structs))
                || f.return_type.as_ref().is_some_and(|t| type_uses_builtin_collection(t, &defined_structs)))
    }) {
        return false;
    }
    for item in &program.items {
        match item {
            Item::Enum(_) | Item::Trait(_) | Item::Impl(_) | Item::Mod(_) => return true,
            Item::Struct(s) if !s.generics.is_empty() => return true,
            Item::Function(f) => {
                if !f.generics.is_empty() || block_needs_lowering(&f.body) {
                    return true;
                }
                if f.params.iter().any(|p| type_expr_needs_lowering(&p.ty)) {
                    return true;
                }
                if f.return_type
                    .as_ref()
                    .map(type_expr_needs_lowering)
                    .unwrap_or(false)
                {
                    return true;
                }
            }
            Item::Struct(s) => {
                if s.fields.iter().any(|f| type_expr_needs_lowering(&f.ty)) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn type_uses_builtin_collection(ty: &TypeExpr, defined_structs: &HashSet<&str>) -> bool {
    match &ty.kind {
        TypeExprKind::Generic { name, args } => {
            if matches!(
                name.as_str(),
                "Vec" | "Map" | "Set" | "Iter" | "IterMut" | "IntoIter"
            ) && !defined_structs.contains(name.as_str())
            {
                return true;
            }
            args.iter().any(|a| match a {
                TypeArg::Type(t) => type_uses_builtin_collection(t, defined_structs),
                TypeArg::ConstInt(_) => false,
            })
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner)
        | TypeExprKind::Slice(inner)
        | TypeExprKind::Array { elem: inner, .. }
        | TypeExprKind::Simd { elem: inner, .. } => {
            type_uses_builtin_collection(inner, defined_structs)
        }
        TypeExprKind::Tuple(elems) => elems
            .iter()
            .any(|e| type_uses_builtin_collection(e, defined_structs)),
        TypeExprKind::FnPtr { params, ret } => {
            params
                .iter()
                .any(|p| type_uses_builtin_collection(p, defined_structs))
                || ret
                    .as_ref()
                    .is_some_and(|r| type_uses_builtin_collection(r, defined_structs))
        }
        _ => false,
    }
}

fn type_expr_needs_lowering(ty: &TypeExpr) -> bool {
    match &ty.kind {
        TypeExprKind::Generic { .. } => true,
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner) => type_expr_needs_lowering(inner),
        TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
            type_expr_needs_lowering(elem)
        }
        TypeExprKind::FnPtr { params, ret } => {
            params.iter().any(type_expr_needs_lowering)
                || ret.as_ref().map(|r| type_expr_needs_lowering(r)).unwrap_or(false)
        }
        _ => false,
    }
}

fn block_needs_lowering(b: &Block) -> bool {
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Let { ty, init, .. } | StmtKind::LetPat { ty, init, .. } => {
                if ty.as_ref().map(type_expr_needs_lowering).unwrap_or(false)
                    || expr_needs_lowering(init)
                {
                    return true;
                }
            }
            StmtKind::Assign { target, value } => {
                if expr_needs_lowering(target) || expr_needs_lowering(value) {
                    return true;
                }
            }
            StmtKind::Expr(e) => {
                if expr_needs_lowering(e) {
                    return true;
                }
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                if expr_needs_lowering(cond)
                    || block_needs_lowering(then_block)
                    || else_block
                        .as_ref()
                        .map(block_needs_lowering)
                        .unwrap_or(false)
                {
                    return true;
                }
            }
            StmtKind::While { cond, body } => {
                if expr_needs_lowering(cond) || block_needs_lowering(body) {
                    return true;
                }
            }
            StmtKind::Scope { body } => {
                if block_needs_lowering(body) {
                    return true;
                }
            }
            StmtKind::Return(opt) => {
                if opt.as_ref().map(expr_needs_lowering).unwrap_or(false) {
                    return true;
                }
            }
            _ => {}
        }
    }
    b.tail_expr
        .as_ref()
        .map(|e| expr_needs_lowering(e))
        .unwrap_or(false)
}

fn expr_needs_lowering(e: &Expr) -> bool {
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
        } => !type_args.is_empty() || args.iter().any(expr_needs_lowering),
        ExprKind::StructLit {
            type_args, fields, ..
        } => !type_args.is_empty() || fields.iter().any(|(_, v)| expr_needs_lowering(v)),
        ExprKind::Unary { expr, .. }
        | ExprKind::Borrow { expr, .. }
        | ExprKind::Deref(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::Await(expr) => expr_needs_lowering(expr),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        } => expr_needs_lowering(lhs) || expr_needs_lowering(rhs),
        ExprKind::ArrayLit(es) => es.iter().any(expr_needs_lowering),
        ExprKind::ArrayRepeat { value, .. } => expr_needs_lowering(value),
        ExprKind::Cast { expr, ty } => expr_needs_lowering(expr) || type_expr_needs_lowering(ty),
        ExprKind::UnsafeBlock(b) => block_needs_lowering(b),
        ExprKind::SimdAssociatedCall { args, .. } => args.iter().any(expr_needs_lowering),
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

/// Same as `lower_high_level_program`, also returning lowered effect implementation metadata.
pub fn lower_high_level_program_with_meta(
    program: &Program,
) -> (Program, Vec<LoweredEffectImpl>, Vec<Diagnostic>) {
    let mut ctx = LowerCtx::default();
    let (lowered, errors) = ctx.run(program);
    (lowered, ctx.lowered_effect_impls, errors)
}

#[derive(Default)]
struct LowerCtx {
    errors: Vec<Diagnostic>,
    traits: HashMap<String, TraitDef>,
    effects: HashMap<String, EffectDef>,
    lowered_effect_impls: Vec<LoweredEffectImpl>,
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
    /// Already monomorphized structs/enums/functions to avoid duplicates.
    mono_structs: HashSet<String>,
    mono_enums: HashSet<String>,
    mono_fns: HashSet<String>,
    /// Pending concrete items produced during lowering.
    out_items: Vec<Item>,
    next_closure_id: usize,
    next_expr_id: usize,
}

impl LowerCtx {
    fn alloc_id(&mut self) -> usize {
        let id = self.next_expr_id;
        self.next_expr_id += 1;
        id
    }

    fn run(&mut self, program: &Program) -> (Program, Vec<Diagnostic>) {
        // 0. Flatten inline `mod foo { ... }` items
        let mut flat_items = Vec::new();
        Self::flatten_items(&program.items, &mut flat_items);

        // 1. Collect traits, generic definitions, and concrete enum variant names
        let mut concrete_impls = Vec::new();
        let mut concrete_items = Vec::new();

        for item in flat_items {
            match item {
                Item::Trait(t) => {
                    self.traits.insert(t.name.clone(), t);
                }
                Item::Effect(ef) => {
                    self.effects.insert(ef.name.clone(), ef.clone());
                    concrete_items.push(Item::Effect(ef));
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
                    self.enum_variants.insert(e.name.clone(), vnames);
                    self.mono_enums.insert(e.name.clone());
                    concrete_items.push(Item::Enum(e));
                }
                Item::Function(f) if !f.generics.is_empty() => {
                    self.generic_fns.insert(f.name.clone(), f);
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
                    concrete_items.push(Item::Struct(s));
                }
                Item::Mod(_) => {}
                other => concrete_items.push(other),
            }
        }

        // 2. Lower concrete `impl` blocks (and validate against traits)
        for imp in concrete_impls {
            let mut lowered_fns = self.lower_impl(&imp, &HashMap::new());
            for f in lowered_fns.drain(..) {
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
                    Item::Function(f) => {
                        for p in &mut f.params {
                            self.rewrite_type_expr(&mut p.ty, &mut new_items);
                        }
                        if let Some(ref mut rt) = f.return_type {
                            self.rewrite_type_expr(rt, &mut new_items);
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
        let mut target_ty = subst_type_expr(&imp.target_type, subst);
        // Resolve generic target type name (e.g. `Option<i64>` -> `Option__i64`)
        let target_name = mangle_type_expr(&target_ty);
        if matches!(target_ty.kind, TypeExprKind::Generic { .. }) {
            target_ty = TypeExpr {
                kind: TypeExprKind::Named(target_name.clone()),
                span: target_ty.span,
            };
        }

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
            for f in fns {
                new_items.push(Item::Function(f));
            }
        }
    }

    fn rewrite_type_expr(&mut self, ty: &mut TypeExpr, new_items: &mut Vec<Item>) {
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
                let mangled = self.instantiate_generic_type(&name_c, &type_args, ty.span, new_items);
                ty.kind = TypeExprKind::Named(mangled);
            }
            TypeExprKind::Ref { inner, .. }
            | TypeExprKind::RawPtr { inner, .. }
            | TypeExprKind::Box(inner) => self.rewrite_type_expr(inner, new_items),
            TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
                self.rewrite_type_expr(elem, new_items)
            }
            TypeExprKind::FnPtr { params, ret } => {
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
        for stmt in &mut block.stmts {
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
                StmtKind::Scope { body } => {
                    self.rewrite_block(body, &mut local_env, expected_ret, new_items);
                }
                StmtKind::Return(opt) => {
                    if let Some(e) = opt {
                        self.rewrite_expr(e, &mut local_env, expected_ret, new_items);
                    }
                }
                _ => {}
            }
        }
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
                        id: self.alloc_id(),
                        kind: ExprKind::IfExpr {
                            cond: Box::new(cond),
                            then_block,
                            else_branch: Some(Box::new(Expr {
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
            | ExprKind::Deref(inner)
            | ExprKind::FieldAccess { base: inner, .. }
            | ExprKind::TryOp(inner)
            | ExprKind::Await(inner) => {
                self.rewrite_expr(inner, env, None, new_items);
            }
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Index {
                base: lhs,
                index: rhs,
            } => {
                self.rewrite_expr(lhs, env, None, new_items);
                self.rewrite_expr(rhs, env, None, new_items);
            }
            ExprKind::ArrayLit(es) => {
                for e in es {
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
            ExprKind::MethodCall { receiver, args, .. } => {
                self.rewrite_expr(receiver, env, None, new_items);
                for a in args {
                    self.rewrite_expr(a, env, None, new_items);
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
                } else if self.generic_structs.contains_key(name) {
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
            ExprKind::PathCall { path, args, .. } => {
                for a in args.iter_mut() {
                    self.rewrite_expr(a, env, None, new_items);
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
                        // Could be associated function `Type::new(...)` or module call `mod::func(...)`
                        let mangled = format!("{}__{}", head, tail);
                        let callee = if self.mono_fns.contains(&mangled)
                            || self.mono_structs.contains(&head)
                        {
                            mangled
                        } else {
                            tail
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
                            id: self.alloc_id(),
                            kind: ExprKind::Borrow {
                                mutable: false,
                                expr: Box::new(Expr {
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
                        kind: TypeExprKind::FnPtr { params: ep, ret: er },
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
                    let fn_name = format!("__closure_{}", cid);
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
                    let env_struct_name = format!("__closure_env_{}", cid);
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
            ExprKind::Provide { bindings, body } => {
                for (_, be) in bindings.iter_mut() {
                    self.rewrite_expr(be, env, None, new_items);
                }
                let mut inner_env = env.clone();
                self.rewrite_block(body, &mut inner_env, expected, new_items);
            }
            ExprKind::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                let mut try_env = env.clone();
                self.rewrite_block(try_block, &mut try_env, expected, new_items);
                let mut catch_env = env.clone();
                self.rewrite_block(catch_block, &mut catch_env, expected, new_items);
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
            return explicit.to_vec();
        }
        let tp_set: HashSet<&str> = gfn.generics.iter().map(|g| g.name()).collect();
        let mut inferred: HashMap<String, TypeExpr> = HashMap::new();
        for (param, arg) in gfn.params.iter().zip(args.iter()) {
            if let Some(arg_ty) = self.quick_infer_type(arg, env) {
                unify_type_expr(&param.ty, &arg_ty, &tp_set, &mut inferred);
            }
        }
        let mut out = Vec::new();
        for tp in &gfn.generics {
            if let Some(t) = inferred.get(tp.name()) {
                out.push(t.clone());
            }
        }
        out
    }

    fn instantiate_generic_fn(
        &mut self,
        gfn: &FnDef,
        type_args: &[TypeExpr],
        call_span: Span,
        new_items: &mut Vec<Item>,
    ) -> String {
        let mut mangled = gfn.name.clone();
        for ta in type_args {
            mangled.push_str("__");
            mangled.push_str(&mangle_type_expr(ta));
        }

        // Validate trait bounds on generic parameters
        for (gp, ta) in gfn.generics.iter().zip(type_args.iter()) {
            let ta_name = mangle_type_expr(ta);
            if let GenericParam::Type { bounds, .. } = gp {
                for bound_path in bounds {
                    if let Some(bound) = bound_path.last() {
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
            for (gp, ta) in gfn.generics.iter().zip(type_args.iter()) {
                subst.insert(gp.name().to_string(), ta.clone());
            }
            let mut concrete = subst_fn_def(gfn, &subst);
            concrete.name = mangled.clone();
            concrete.generics.clear();
            new_items.push(Item::Function(concrete));
        }
        mangled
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
            ExprKind::StringLit(_) => Some(TypeExpr {
                kind: TypeExprKind::Named("str".to_string()),
                span,
            }),
            ExprKind::UnitLit => Some(TypeExpr {
                kind: TypeExprKind::Unit,
                span,
            }),
            ExprKind::Ident(n) => env.get(n).cloned(),
            ExprKind::Borrow { mutable, expr: inner } => {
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
                StmtKind::Scope { body } => self.renumber_block(body),
                StmtKind::Return(opt) => {
                    if let Some(e) = opt {
                        self.renumber_expr(e);
                    }
                }
                _ => {}
            }
        }
        if let Some(ref mut t) = b.tail_expr {
            self.renumber_expr(t);
        }
    }

    fn renumber_expr(&mut self, e: &mut Expr) {
        e.id = self.alloc_id();
        match &mut e.kind {
            ExprKind::Unary { expr, .. }
            | ExprKind::Borrow { expr, .. }
            | ExprKind::Deref(expr)
            | ExprKind::FieldAccess { base: expr, .. }
            | ExprKind::Cast { expr, .. }
            | ExprKind::TryOp(expr)
            | ExprKind::Await(expr) => self.renumber_expr(expr),
            ExprKind::Binary { lhs, rhs, .. }
            | ExprKind::Index {
                base: lhs,
                index: rhs,
            } => {
                self.renumber_expr(lhs);
                self.renumber_expr(rhs);
            }
            ExprKind::Call { args, .. }
            | ExprKind::PathCall { args, .. }
            | ExprKind::SimdAssociatedCall { args, .. }
            | ExprKind::ArrayLit(args) => {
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
            ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => self.renumber_block(b),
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
            ExprKind::Provide { bindings, body } => {
                for (_, be) in bindings {
                    self.renumber_expr(be);
                }
                self.renumber_block(body);
            }
            ExprKind::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                self.renumber_block(try_block);
                self.renumber_block(catch_block);
            }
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

fn unify_type_expr(
    param_ty: &TypeExpr,
    arg_ty: &TypeExpr,
    tp_set: &HashSet<&str>,
    out: &mut HashMap<String, TypeExpr>,
) {
    match (&param_ty.kind, &arg_ty.kind) {
        (TypeExprKind::Named(n), _) if tp_set.contains(n.as_str()) => {
            out.entry(n.clone()).or_insert_with(|| arg_ty.clone());
        }
        (TypeExprKind::Ref { inner: pi, .. }, TypeExprKind::Ref { inner: ai, .. })
        | (TypeExprKind::Box(pi), TypeExprKind::Box(ai))
        | (TypeExprKind::Array { elem: pi, .. }, TypeExprKind::Array { elem: ai, .. }) => {
            unify_type_expr(pi, ai, tp_set, out);
        }
        (TypeExprKind::Ref { inner: pi, .. }, _) => {
            unify_type_expr(pi, arg_ty, tp_set, out);
        }
        _ => {}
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
        TypeExprKind::FnPtr { params, ret } => TypeExpr {
            kind: TypeExprKind::FnPtr {
                params: params.iter().map(|p| subst_type_expr(p, subst)).collect(),
                ret: ret.as_ref().map(|r| Box::new(subst_type_expr(r, subst))),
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
                    StmtKind::Scope { body } => StmtKind::Scope {
                        body: subst_block(body, subst),
                    },
                    StmtKind::Return(opt) => {
                        StmtKind::Return(opt.as_ref().map(|e| subst_expr(e, subst)))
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
        ExprKind::UnsafeBlock(b) => ExprKind::UnsafeBlock(subst_block(b, subst)),
        ExprKind::Provide { bindings, body } => ExprKind::Provide {
            bindings: bindings
                .iter()
                .map(|(p, e)| (p.clone(), subst_expr(e, subst)))
                .collect(),
            body: subst_block(body, subst),
        },
        ExprKind::TryCatch {
            try_block,
            catch_pat,
            catch_block,
        } => ExprKind::TryCatch {
            try_block: subst_block(try_block, subst),
            catch_pat: catch_pat.clone(),
            catch_block: subst_block(catch_block, subst),
        },
        ExprKind::Await(inner) => ExprKind::Await(Box::new(subst_expr(inner, subst))),
        other => other.clone(),
    };
    Expr {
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
        | ExprKind::Deref(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::TryOp(expr)
        | ExprKind::Await(expr) => collect_free_vars(expr, bound, outer_env, out),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        } => {
            collect_free_vars(lhs, bound, outer_env, out);
            collect_free_vars(rhs, bound, outer_env, out);
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::ArrayLit(args) => {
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
        ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
            let mut inner_bound = bound.clone();
            for s in &b.stmts {
                match &s.kind {
                    StmtKind::Let { name, init, .. } => {
                        collect_free_vars(init, &inner_bound, outer_env, out);
                        inner_bound.insert(name.clone());
                    }
                    StmtKind::Assign { target, value } => {
                        collect_free_vars(target, &inner_bound, outer_env, out);
                        collect_free_vars(value, &inner_bound, outer_env, out);
                    }
                    StmtKind::Expr(ex) => collect_free_vars(ex, &inner_bound, outer_env, out),
                    StmtKind::Return(Some(ex)) => {
                        collect_free_vars(ex, &inner_bound, outer_env, out)
                    }
                    _ => {}
                }
            }
            if let Some(ref t) = b.tail_expr {
                collect_free_vars(t, &inner_bound, outer_env, out);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_free_vars(cond, bound, outer_env, out);
            let t_expr = Expr {
                id: 0,
                kind: ExprKind::BlockExpr(then_block.clone()),
                span: then_block.span,
            };
            collect_free_vars(&t_expr, bound, outer_env, out);
            if let Some(eb) = else_branch {
                collect_free_vars(eb, bound, outer_env, out);
            }
        }
        ExprKind::Provide { bindings, body } => {
            for (_, be) in bindings {
                collect_free_vars(be, bound, outer_env, out);
            }
            let b_expr = Expr {
                id: 0,
                kind: ExprKind::BlockExpr(body.clone()),
                span: body.span,
            };
            collect_free_vars(&b_expr, bound, outer_env, out);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            let t_expr = Expr {
                id: 0,
                kind: ExprKind::BlockExpr(try_block.clone()),
                span: try_block.span,
            };
            collect_free_vars(&t_expr, bound, outer_env, out);
            let c_expr = Expr {
                id: 0,
                kind: ExprKind::BlockExpr(catch_block.clone()),
                span: catch_block.span,
            };
            collect_free_vars(&c_expr, bound, outer_env, out);
        }
        _ => {}
    }
}

fn rewrite_captured_idents(e: &mut Expr, captures: &HashSet<String>) {
    let span = e.span;
    match &mut e.kind {
        ExprKind::Ident(n) if captures.contains(n) => {
            let field = n.clone();
            e.kind = ExprKind::FieldAccess {
                base: Box::new(Expr {
                    id: 0,
                    kind: ExprKind::Ident("__env".to_string()),
                    span,
                }),
                field,
            };
        }
        ExprKind::Unary { expr, .. }
        | ExprKind::Borrow { expr, .. }
        | ExprKind::Deref(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::Cast { expr, .. }
        | ExprKind::TryOp(expr)
        | ExprKind::Await(expr) => rewrite_captured_idents(expr, captures),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        } => {
            rewrite_captured_idents(lhs, captures);
            rewrite_captured_idents(rhs, captures);
        }
        ExprKind::Call { args, .. }
        | ExprKind::PathCall { args, .. }
        | ExprKind::ArrayLit(args) => {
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
        ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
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
                    StmtKind::Return(Some(ex)) => rewrite_captured_idents(ex, captures),
                    _ => {}
                }
            }
            if let Some(ref mut t) = b.tail_expr {
                rewrite_captured_idents(t, captures);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            rewrite_captured_idents(cond, captures);
            let mut tb = Expr {
                id: 0,
                kind: ExprKind::BlockExpr(then_block.clone()),
                span: then_block.span,
            };
            rewrite_captured_idents(&mut tb, captures);
            if let ExprKind::BlockExpr(new_tb) = tb.kind {
                *then_block = new_tb;
            }
            if let Some(eb) = else_branch {
                rewrite_captured_idents(eb, captures);
            }
        }
        _ => {}
    }
}
