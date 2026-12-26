use std::collections::{HashMap, HashSet};

use ichor_ast::MarkerTrait;
use ichor_span::{Diagnostic, Span};

use crate::{StructInfo, Type};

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
    /// Path from outermost struct to innermost offending field, e.g. `["Outer.inner", "Inner.raw"]`.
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

pub fn check_type_send(
    ty: &Type,
    structs: &HashMap<String, StructInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
) -> Result<(), TraitViolation> {
    let mut visiting = HashSet::new();
    check_trait_inner(ty, MarkerTrait::Send, structs, trait_impls, &mut visiting)
}

pub fn check_type_sync(
    ty: &Type,
    structs: &HashMap<String, StructInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
) -> Result<(), TraitViolation> {
    let mut visiting = HashSet::new();
    check_trait_inner(ty, MarkerTrait::Sync, structs, trait_impls, &mut visiting)
}

fn check_trait_inner(
    ty: &Type,
    trait_kind: MarkerTrait,
    structs: &HashMap<String, StructInfo>,
    trait_impls: &HashMap<(String, MarkerTrait), TraitImplInfo>,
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
        | Type::TypeParam(_)
        | Type::Error => Ok(()),

        Type::Tuple(elems) => {
            for e in elems {
                check_trait_inner(e, trait_kind, structs, trait_impls, visiting)?;
            }
            Ok(())
        }
        Type::Slice(inner) => check_trait_inner(inner, trait_kind, structs, trait_impls, visiting),
        Type::Generic { args, .. } => {
            for a in args {
                check_trait_inner(a, trait_kind, structs, trait_impls, visiting)?;
            }
            Ok(())
        }
        Type::Enum(_) => Ok(()),

        Type::RawPtr { .. } => Err(TraitViolation {
            missing_trait: trait_kind,
            offending_type: ty.to_string(),
            field_path: Vec::new(),
            field_span: None,
            reason: format!("raw pointer `{}` does not implement `{}`", ty, trait_kind),
        }),

        Type::Box(inner) | Type::Array { elem: inner, .. } => {
            check_trait_inner(inner, trait_kind, structs, trait_impls, visiting)
        }

        Type::Ref {
            mutable: false,
            inner,
        } => {
            // `&T` is `Send` iff `T: Sync`; `&T` is `Sync` iff `T: Sync`.
            check_trait_inner(inner, MarkerTrait::Sync, structs, trait_impls, visiting)
        }

        Type::Ref {
            mutable: true,
            inner,
        } => {
            // `&mut T` is `Send` iff `T: Send`; `&mut T` is `Sync` iff `T: Sync`.
            check_trait_inner(inner, trait_kind, structs, trait_impls, visiting)
        }

        Type::Struct(name) => {
            if let Some(info) = trait_impls.get(&(name.clone(), trait_kind)) {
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

            let res = if let Some(sinfo) = structs.get(name) {
                let mut err = None;
                for (fname, fty) in &sinfo.fields {
                    if let Err(mut v) =
                        check_trait_inner(fty, trait_kind, structs, trait_impls, visiting)
                    {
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
