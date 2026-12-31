use std::collections::{HashMap, HashSet};

use ichor_ast::MarkerTrait;
use ichor_span::{Diagnostic, Span};

use crate::{subst_type_params, EnumInfo, StructInfo, Type};

#[derive(Debug, Clone)]
pub struct TraitImplInfo {
    pub is_unsafe: bool,
    pub is_negative: bool,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TraitViolation {
    pub missing_trait: MarkerTrait,
    pub offending_type: String,
    /// Path from outermost struct/enum to innermost offending field, e.g. `["Outer.inner", "Inner.raw"]`.
    pub field_path: Vec<String>,
    pub field_span: Option<Span>,
    pub reason: String,
}

impl TraitViolation {
    pub fn offending_field_desc(&self) -> Option<String> {
        if self.field_path.is_empty() {
            None
        } else {
            let mut parts = self.field_path.clone();
            parts.reverse();
            Some(parts.join(" -> "))
        }
    }
}

pub struct ConcurrencyCtx<'a> {
    pub structs: &'a HashMap<String, StructInfo>,
    pub enums: &'a HashMap<String, EnumInfo>,
    pub trait_impls: &'a HashMap<(String, MarkerTrait), TraitImplInfo>,
    pub struct_generics: &'a HashMap<String, Vec<String>>,
    pub type_param_bounds: &'a HashMap<String, HashSet<MarkerTrait>>,
}

pub fn check_type_send(ty: &Type, ctx: &ConcurrencyCtx<'_>) -> Result<(), TraitViolation> {
    let mut visiting = HashSet::new();
    check_trait_inner(ty, MarkerTrait::Send, ctx, &mut visiting)
}

pub fn check_type_sync(ty: &Type, ctx: &ConcurrencyCtx<'_>) -> Result<(), TraitViolation> {
    let mut visiting = HashSet::new();
    check_trait_inner(ty, MarkerTrait::Sync, ctx, &mut visiting)
}

fn check_enum_variants(
    name: &str,
    einfo: &EnumInfo,
    subst: Option<&HashMap<String, Type>>,
    trait_kind: MarkerTrait,
    ctx: &ConcurrencyCtx<'_>,
    visiting: &mut HashSet<(String, MarkerTrait)>,
) -> Result<(), TraitViolation> {
    for variant in &einfo.variants {
        for (idx, fty) in variant.tuple_fields.iter().enumerate() {
            let inst_ty = match subst {
                Some(s) => subst_type_params(fty, s),
                None => fty.clone(),
            };
            if let Err(mut v) = check_trait_inner(&inst_ty, trait_kind, ctx, visiting) {
                v.field_path
                    .push(format!("{}::{}.{}", name, variant.name, idx));
                if v.field_span.is_none() {
                    v.field_span = Some(einfo.span);
                }
                return Err(v);
            }
        }
        for (fname, fty) in &variant.struct_fields {
            let inst_ty = match subst {
                Some(s) => subst_type_params(fty, s),
                None => fty.clone(),
            };
            if let Err(mut v) = check_trait_inner(&inst_ty, trait_kind, ctx, visiting) {
                v.field_path
                    .push(format!("{}::{}.{}", name, variant.name, fname));
                if v.field_span.is_none() {
                    v.field_span = Some(einfo.span);
                }
                return Err(v);
            }
        }
        if variant.tuple_fields.is_empty() && variant.struct_fields.is_empty() {
            for (fname, fty) in &variant.fields {
                let inst_ty = match subst {
                    Some(s) => subst_type_params(fty, s),
                    None => fty.clone(),
                };
                if let Err(mut v) = check_trait_inner(&inst_ty, trait_kind, ctx, visiting) {
                    v.field_path
                        .push(format!("{}::{}.{}", name, variant.name, fname));
                    if v.field_span.is_none() {
                        v.field_span = Some(einfo.span);
                    }
                    return Err(v);
                }
            }
        }
    }
    Ok(())
}

fn check_trait_inner(
    ty: &Type,
    trait_kind: MarkerTrait,
    ctx: &ConcurrencyCtx<'_>,
    visiting: &mut HashSet<(String, MarkerTrait)>,
) -> Result<(), TraitViolation> {
    match ty {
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
        | Type::Error => Ok(()),

        Type::Closure { captures, .. } => {
            for (cap_name, cap_ty) in captures.iter() {
                if let Err(mut v) = check_trait_inner(cap_ty, trait_kind, ctx, visiting) {
                    v.field_path.push(format!("closure.{}", cap_name));
                    return Err(v);
                }
            }
            Ok(())
        }

        Type::TypeParam(name) => {
            let has_bound = ctx
                .type_param_bounds
                .get(name)
                .is_some_and(|bounds| bounds.contains(&trait_kind));
            if has_bound {
                Ok(())
            } else {
                Err(TraitViolation {
                    missing_trait: trait_kind,
                    offending_type: name.clone(),
                    field_path: Vec::new(),
                    field_span: None,
                    reason: format!(
                        "generic type parameter `{}` is not bounded by `{}` (add `{}: {}`)",
                        name, trait_kind, name, trait_kind
                    ),
                })
            }
        }

        Type::Tuple(elems) => {
            for e in elems {
                check_trait_inner(e, trait_kind, ctx, visiting)?;
            }
            Ok(())
        }
        Type::Slice(inner) => check_trait_inner(inner, trait_kind, ctx, visiting),

        Type::Generic { name, args } => {
            if let Some(info) = ctx.trait_impls.get(&(name.clone(), trait_kind)) {
                if !info.is_negative {
                    return Ok(());
                } else {
                    return Err(TraitViolation {
                        missing_trait: trait_kind,
                        offending_type: ty.to_string(),
                        field_path: Vec::new(),
                        field_span: Some(info.span),
                        reason: format!(
                            "type `{}` explicitly opts out of `{}` (`impl !{} for {}`)",
                            name, trait_kind, trait_kind, name
                        ),
                    });
                }
            }

            let visit_key = (format!("generic:{}", ty), trait_kind);
            if !visiting.insert(visit_key.clone()) {
                return Ok(());
            }

            let res = if let Some(sinfo) = ctx.structs.get(name) {
                let mut subst = HashMap::new();
                if let Some(params) = ctx.struct_generics.get(name) {
                    for (p, a) in params.iter().zip(args.iter()) {
                        subst.insert(p.clone(), a.clone());
                    }
                }
                let mut err = None;
                for (fname, fty) in &sinfo.fields {
                    let inst_ty = subst_type_params(fty, &subst);
                    if let Err(mut v) = check_trait_inner(&inst_ty, trait_kind, ctx, visiting) {
                        v.field_path.push(format!("{}.{}", name, fname));
                        if v.field_span.is_none() {
                            v.field_span = sinfo.field_spans.get(fname).copied();
                        }
                        err = Some(v);
                        break;
                    }
                }
                match err {
                    Some(v) => Err(v),
                    None => Ok(()),
                }
            } else if let Some(einfo) = ctx.enums.get(name) {
                let mut subst = HashMap::new();
                for (p, a) in einfo.generics.iter().zip(args.iter()) {
                    subst.insert(p.clone(), a.clone());
                }
                check_enum_variants(name, einfo, Some(&subst), trait_kind, ctx, visiting)
            } else {
                let mut err = None;
                for a in args {
                    if let Err(v) = check_trait_inner(a, trait_kind, ctx, visiting) {
                        err = Some(v);
                        break;
                    }
                }
                match err {
                    Some(v) => Err(v),
                    None => Ok(()),
                }
            };

            visiting.remove(&visit_key);
            res
        }

        Type::Enum(name) => {
            if let Some(info) = ctx.trait_impls.get(&(name.clone(), trait_kind)) {
                if !info.is_negative {
                    return Ok(());
                } else {
                    return Err(TraitViolation {
                        missing_trait: trait_kind,
                        offending_type: name.clone(),
                        field_path: Vec::new(),
                        field_span: Some(info.span),
                        reason: format!(
                            "enum `{}` explicitly opts out of `{}` (`impl !{} for {}`)",
                            name, trait_kind, trait_kind, name
                        ),
                    });
                }
            }

            let visit_key = (format!("enum:{}", name), trait_kind);
            if !visiting.insert(visit_key.clone()) {
                return Ok(());
            }

            let res = if let Some(einfo) = ctx.enums.get(name) {
                check_enum_variants(name, einfo, None, trait_kind, ctx, visiting)
            } else {
                Ok(())
            };

            visiting.remove(&visit_key);
            res
        }

        Type::RawPtr { .. } => Err(TraitViolation {
            missing_trait: trait_kind,
            offending_type: ty.to_string(),
            field_path: Vec::new(),
            field_span: None,
            reason: format!("raw pointer `{}` does not implement `{}`", ty, trait_kind),
        }),

        Type::Box(inner) | Type::Array { elem: inner, .. } => {
            check_trait_inner(inner, trait_kind, ctx, visiting)
        }

        Type::Ref {
            mutable: false,
            inner,
        } => {
            // `&T` is `Send` iff `T: Sync`; `&T` is `Sync` iff `T: Sync`.
            check_trait_inner(inner, MarkerTrait::Sync, ctx, visiting)
        }

        Type::Ref {
            mutable: true,
            inner,
        } => {
            // `&mut T` is `Send` iff `T: Send`; `&mut T` is `Sync` iff `T: Sync`.
            check_trait_inner(inner, trait_kind, ctx, visiting)
        }

        Type::Struct(name) => {
            if let Some(info) = ctx.trait_impls.get(&(name.clone(), trait_kind)) {
                if !info.is_negative {
                    return Ok(());
                } else {
                    return Err(TraitViolation {
                        missing_trait: trait_kind,
                        offending_type: name.clone(),
                        field_path: Vec::new(),
                        field_span: Some(info.span),
                        reason: format!(
                            "type `{}` explicitly opts out of `{}` (`impl !{} for {}`)",
                            name, trait_kind, trait_kind, name
                        ),
                    });
                }
            }

            // Coinductive cycle guard for recursive structs
            if !visiting.insert((name.clone(), trait_kind)) {
                return Ok(());
            }

            let res = if let Some(sinfo) = ctx.structs.get(name) {
                let mut err = None;
                for (fname, fty) in &sinfo.fields {
                    if let Err(mut v) = check_trait_inner(fty, trait_kind, ctx, visiting) {
                        v.field_path.push(format!("{}.{}", name, fname));
                        if v.field_span.is_none() {
                            v.field_span = sinfo.field_spans.get(fname).copied();
                        }
                        err = Some(v);
                        break;
                    }
                }
                match err {
                    Some(v) => Err(v),
                    None => Ok(()),
                }
            } else {
                Err(TraitViolation {
                    missing_trait: trait_kind,
                    offending_type: name.clone(),
                    field_path: Vec::new(),
                    field_span: None,
                    reason: format!(
                        "struct `{}` has no known definition and cannot be proven `{}`",
                        name, trait_kind
                    ),
                })
            };

            visiting.remove(&(name.clone(), trait_kind));
            res
        }
    }
}

pub fn build_trait_violation_diagnostic(
    boundary: &str,
    root_ty: &Type,
    violation: &TraitViolation,
    arg_span: Span,
) -> Diagnostic {
    let code = match violation.missing_trait {
        MarkerTrait::Send => "E0601",
        MarkerTrait::Sync => "E0602",
    };

    let field_clause = match violation.offending_field_desc() {
        Some(path) => format!(
            " because field `{}` has non-`{}` type `{}`",
            path, violation.missing_trait, violation.offending_type
        ),
        None => format!(
            " because `{}` does not implement `{}`",
            violation.offending_type, violation.missing_trait
        ),
    };

    let action_desc = match violation.missing_trait {
        MarkerTrait::Send => format!(
            "cannot transfer `{}` across thread boundary `{}`: `{}` does not implement `Send`{}",
            root_ty, boundary, root_ty, field_clause
        ),
        MarkerTrait::Sync => format!(
            "cannot share `{}` across thread boundary `{}`: `{}` does not implement `Sync`{}",
            root_ty, boundary, root_ty, field_clause
        ),
    };

    let mut diag = Diagnostic::error(code, action_desc, arg_span).with_primary_label(format!(
        "`{}` is not `{}` here",
        root_ty, violation.missing_trait
    ));

    if let Some(fspan) = violation.field_span {
        let label = match violation.offending_field_desc() {
            Some(path) => format!(
                "offending field `{}` of type `{}` does not implement `{}`",
                path, violation.offending_type, violation.missing_trait
            ),
            None => violation.reason.clone(),
        };
        diag = diag.with_secondary_span(fspan, label);
    }

    let note = match violation.missing_trait {
        MarkerTrait::Sync => {
            "wrap shared mutable or interior-mutable state in `Mutex`, `RwLock`, or `AtomicI64` before sharing references across threads"
        }
        MarkerTrait::Send => {
            "only types whose fields all implement `Send` can cross thread boundaries; replace non-`Send` fields (such as raw pointers or `Rc`) with `Mutex`, `RwLock`, `AtomicI64`, or a `Channel`"
        }
    };
    diag.with_note(note, None)
}
