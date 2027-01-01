use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ichor_ast::{Pattern, PatternKind};
use ichor_span::Span;
use ichor_typeck::Type;

use crate::types::{is_arena_type, BorrowChecker, Origin, VarInfo, VarState};

impl<'a> BorrowChecker<'a> {
    pub(crate) fn bind_pattern_vars(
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
}

pub(crate) fn collect_pattern_bound_names(pat: &Pattern, bound: &mut HashSet<String>) {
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
