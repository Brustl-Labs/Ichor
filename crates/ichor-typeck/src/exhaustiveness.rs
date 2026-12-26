//! Maranget usefulness-matrix exhaustiveness and reachability checking for `match` expressions.

use std::collections::HashMap;

use ichor_ast::{MatchArm, Pattern, PatternKind};
use ichor_span::{Diagnostic, Span};

use crate::{EnumInfo, StructInfo, Type, TypeEnv};

const MAX_WITNESSES: usize = 4;
const MAX_DEPTH: usize = 32;

pub struct ExhaustivenessCtx<'a> {
    pub structs: &'a HashMap<String, StructInfo>,
    pub env: Option<&'a TypeEnv>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ctor {
    EnumVariant {
        enum_name: String,
        variant_name: String,
        is_struct: bool,
        field_names: Vec<String>,
        arity: usize,
    },
    Struct {
        name: String,
        is_tuple: bool,
        field_names: Vec<String>,
    },
    Tuple(usize),
    Slice(usize),
    Bool(bool),
    IntRange(i128, i128),
    Char(char),
    Float(u64),
    Str(String),
    Unit,
    /// Open/unmatched sentinel constructor representing a value not covered by any explicit pattern.
    NonExhaustive,
}

impl Ctor {
    fn arity(&self) -> usize {
        match self {
            Ctor::EnumVariant { arity, .. } => *arity,
            Ctor::Struct { field_names, .. } => field_names.len(),
            Ctor::Tuple(n) | Ctor::Slice(n) => *n,
            Ctor::Bool(_)
            | Ctor::IntRange(_, _)
            | Ctor::Char(_)
            | Ctor::Float(_)
            | Ctor::Str(_)
            | Ctor::Unit
            | Ctor::NonExhaustive => 0,
        }
    }

    fn matches(&self, other: &Ctor) -> bool {
        match (self, other) {
            (
                Ctor::EnumVariant {
                    enum_name: e1,
                    variant_name: v1,
                    ..
                },
                Ctor::EnumVariant {
                    enum_name: e2,
                    variant_name: v2,
                    ..
                },
            ) => e1 == e2 && v1 == v2,
            (Ctor::Struct { name: n1, .. }, Ctor::Struct { name: n2, .. }) => n1 == n2,
            (Ctor::Tuple(a), Ctor::Tuple(b)) => a == b,
            (Ctor::Slice(a), Ctor::Slice(b)) => a == b,
            (Ctor::Bool(a), Ctor::Bool(b)) => a == b,
            (Ctor::IntRange(a1, a2), Ctor::IntRange(b1, b2)) => a1 <= b2 && b1 <= a2,
            (Ctor::Char(a), Ctor::Char(b)) => a == b,
            (Ctor::Float(a), Ctor::Float(b)) => a == b,
            (Ctor::Str(a), Ctor::Str(b)) => a == b,
            (Ctor::Unit, Ctor::Unit) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
enum DeconstructedPat {
    Wildcard,
    Or(Vec<DeconstructedPat>),
    Ctor {
        ctor: Ctor,
        fields: Vec<DeconstructedPat>,
    },
    /// Empty pattern (e.g., an inverted range `5..3`) that matches no values.
    Empty,
}

#[derive(Debug, Clone)]
struct Witness {
    ctor: Option<Ctor>,
    fields: Vec<Witness>,
}

impl Witness {
    fn wildcard() -> Self {
        Self {
            ctor: None,
            fields: Vec::new(),
        }
    }

    fn is_wildcard(&self) -> bool {
        self.ctor.is_none()
    }

    fn format(&self) -> String {
        let Some(ref ctor) = self.ctor else {
            return "_".to_string();
        };
        match ctor {
            Ctor::NonExhaustive => "_".to_string(),
            Ctor::Unit => "()".to_string(),
            Ctor::Bool(b) => b.to_string(),
            Ctor::IntRange(lo, hi) => {
                if lo == hi {
                    lo.to_string()
                } else {
                    format!("{}..={}", lo, hi)
                }
            }
            Ctor::Char(c) => format!("{:?}", c),
            Ctor::Float(bits) => format!("{}", f64::from_bits(*bits)),
            Ctor::Str(s) => format!("{:?}", s),
            Ctor::Tuple(_) => {
                let inner: Vec<String> = self.fields.iter().map(Witness::format).collect();
                format!("({})", inner.join(", "))
            }
            Ctor::Slice(_) => {
                let inner: Vec<String> = self.fields.iter().map(Witness::format).collect();
                format!("[{}]", inner.join(", "))
            }
            Ctor::Struct {
                name,
                is_tuple,
                field_names,
            } => {
                if *is_tuple {
                    let inner: Vec<String> = self.fields.iter().map(Witness::format).collect();
                    format!("{}({})", name, inner.join(", "))
                } else if self.fields.is_empty() {
                    format!("{} {{}}", name)
                } else if self.fields.iter().all(Witness::is_wildcard) {
                    format!("{} {{ .. }}", name)
                } else {
                    let mut parts = Vec::new();
                    let mut omitted = false;
                    for (fname, fw) in field_names.iter().zip(self.fields.iter()) {
                        if fw.is_wildcard() {
                            omitted = true;
                        } else {
                            parts.push(format!("{}: {}", fname, fw.format()));
                        }
                    }
                    if omitted {
                        parts.push("..".to_string());
                    }
                    format!("{} {{ {} }}", name, parts.join(", "))
                }
            }
            Ctor::EnumVariant {
                enum_name,
                variant_name,
                is_struct,
                field_names,
                arity,
            } => {
                let head = if enum_name == "Option" || enum_name == "Result" {
                    variant_name.clone()
                } else {
                    format!("{}::{}", enum_name, variant_name)
                };
                if *arity == 0 {
                    head
                } else if *is_struct {
                    if self.fields.iter().all(Witness::is_wildcard) {
                        format!("{} {{ .. }}", head)
                    } else {
                        let mut parts = Vec::new();
                        let mut omitted = false;
                        for (fname, fw) in field_names.iter().zip(self.fields.iter()) {
                            if fw.is_wildcard() {
                                omitted = true;
                            } else {
                                parts.push(format!("{}: {}", fname, fw.format()));
                            }
                        }
                        if omitted {
                            parts.push("..".to_string());
                        }
                        format!("{} {{ {} }}", head, parts.join(", "))
                    }
                } else {
                    let inner: Vec<String> = self.fields.iter().map(Witness::format).collect();
                    format!("{}({})", head, inner.join(", "))
                }
            }
        }
    }
}

fn peel_refs(ty: &Type) -> &Type {
    match ty {
        Type::Ref { inner, .. } => peel_refs(inner),
        other => other,
    }
}

fn int_domain(ty: &Type) -> Option<(i128, i128)> {
    match peel_refs(ty) {
        Type::I8 => Some((i8::MIN as i128, i8::MAX as i128)),
        Type::U8 => Some((u8::MIN as i128, u8::MAX as i128)),
        Type::I16 => Some((i16::MIN as i128, i16::MAX as i128)),
        Type::U16 => Some((u16::MIN as i128, u16::MAX as i128)),
        Type::I32 => Some((i32::MIN as i128, i32::MAX as i128)),
        Type::U32 => Some((u32::MIN as i128, u32::MAX as i128)),
        Type::I64 => Some((i64::MIN as i128, i64::MAX as i128)),
        Type::U64 => Some((u64::MIN as i128, u64::MAX as i128)),
        _ => None,
    }
}

struct EnumVariantDesc {
    enum_name: String,
    variant_name: String,
    is_struct: bool,
    field_names: Vec<String>,
    field_tys: Vec<Type>,
}

fn enum_variants_for_type(ctx: &ExhaustivenessCtx<'_>, ty: &Type) -> Option<Vec<EnumVariantDesc>> {
    match peel_refs(ty) {
        Type::Enum(ename) => {
            let en: &EnumInfo = ctx.env?.enums.get(ename)?;
            let mut out = Vec::with_capacity(en.variants.len());
            for v in &en.variants {
                if v.is_struct {
                    out.push(EnumVariantDesc {
                        enum_name: en.name.clone(),
                        variant_name: v.name.clone(),
                        is_struct: true,
                        field_names: v.struct_fields.iter().map(|(n, _)| n.clone()).collect(),
                        field_tys: v.struct_fields.iter().map(|(_, t)| t.clone()).collect(),
                    });
                } else if v.is_tuple {
                    out.push(EnumVariantDesc {
                        enum_name: en.name.clone(),
                        variant_name: v.name.clone(),
                        is_struct: false,
                        field_names: Vec::new(),
                        field_tys: v.tuple_fields.clone(),
                    });
                } else {
                    out.push(EnumVariantDesc {
                        enum_name: en.name.clone(),
                        variant_name: v.name.clone(),
                        is_struct: false,
                        field_names: Vec::new(),
                        field_tys: Vec::new(),
                    });
                }
            }
            Some(out)
        }
        Type::Generic { name, args } if name == "Option" => {
            let inner = args.first().cloned().unwrap_or(Type::Error);
            Some(vec![
                EnumVariantDesc {
                    enum_name: "Option".to_string(),
                    variant_name: "Some".to_string(),
                    is_struct: false,
                    field_names: Vec::new(),
                    field_tys: vec![inner],
                },
                EnumVariantDesc {
                    enum_name: "Option".to_string(),
                    variant_name: "None".to_string(),
                    is_struct: false,
                    field_names: Vec::new(),
                    field_tys: Vec::new(),
                },
            ])
        }
        Type::Generic { name, args } if name == "Result" => {
            let ok_ty = args.first().cloned().unwrap_or(Type::Error);
            let err_ty = args.get(1).cloned().unwrap_or(Type::Error);
            Some(vec![
                EnumVariantDesc {
                    enum_name: "Result".to_string(),
                    variant_name: "Ok".to_string(),
                    is_struct: false,
                    field_names: Vec::new(),
                    field_tys: vec![ok_ty],
                },
                EnumVariantDesc {
                    enum_name: "Result".to_string(),
                    variant_name: "Err".to_string(),
                    is_struct: false,
                    field_names: Vec::new(),
                    field_tys: vec![err_ty],
                },
            ])
        }
        _ => None,
    }
}

fn deconstruct_pattern(ctx: &ExhaustivenessCtx<'_>, pat: &Pattern, ty: &Type) -> DeconstructedPat {
    let peeled = peel_refs(ty);
    match &pat.kind {
        PatternKind::Wildcard => DeconstructedPat::Wildcard,
        PatternKind::Binding { name, .. } => {
            // Check if `name` is a unit variant of the scrutinee enum.
            if let Some(variants) = enum_variants_for_type(ctx, peeled) {
                if let Some(v) = variants
                    .iter()
                    .find(|v| v.variant_name == *name && v.field_tys.is_empty())
                {
                    return DeconstructedPat::Ctor {
                        ctor: Ctor::EnumVariant {
                            enum_name: v.enum_name.clone(),
                            variant_name: v.variant_name.clone(),
                            is_struct: v.is_struct,
                            field_names: Vec::new(),
                            arity: 0,
                        },
                        fields: Vec::new(),
                    };
                }
            }
            DeconstructedPat::Wildcard
        }
        PatternKind::BoolLit(b) => DeconstructedPat::Ctor {
            ctor: Ctor::Bool(*b),
            fields: Vec::new(),
        },
        PatternKind::IntLit(v) => {
            let val = *v as i128;
            if let Some((min, max)) = int_domain(peeled) {
                if val < min || val > max {
                    return DeconstructedPat::Empty;
                }
            }
            DeconstructedPat::Ctor {
                ctor: Ctor::IntRange(val, val),
                fields: Vec::new(),
            }
        }
        PatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            let lo = *start as i128;
            let hi = if *inclusive {
                *end as i128
            } else {
                (*end as i128) - 1
            };
            if lo > hi {
                return DeconstructedPat::Empty;
            }
            let (lo, hi) = if let Some((min, max)) = int_domain(peeled) {
                let c_lo = lo.max(min);
                let c_hi = hi.min(max);
                if c_lo > c_hi {
                    return DeconstructedPat::Empty;
                }
                (c_lo, c_hi)
            } else {
                (lo, hi)
            };
            DeconstructedPat::Ctor {
                ctor: Ctor::IntRange(lo, hi),
                fields: Vec::new(),
            }
        }
        PatternKind::CharLit(c) => DeconstructedPat::Ctor {
            ctor: Ctor::Char(*c),
            fields: Vec::new(),
        },
        PatternKind::FloatLit(f) => DeconstructedPat::Ctor {
            ctor: Ctor::Float(f.to_bits()),
            fields: Vec::new(),
        },
        PatternKind::StringLit(s) => DeconstructedPat::Ctor {
            ctor: Ctor::Str(s.clone()),
            fields: Vec::new(),
        },
        PatternKind::Or(alts) => {
            let mut flattened = Vec::new();
            for a in alts {
                match deconstruct_pattern(ctx, a, ty) {
                    DeconstructedPat::Or(inner) => flattened.extend(inner),
                    DeconstructedPat::Empty => {}
                    other => flattened.push(other),
                }
            }
            if flattened.is_empty() {
                DeconstructedPat::Empty
            } else if flattened.len() == 1 {
                flattened.into_iter().next().unwrap()
            } else {
                DeconstructedPat::Or(flattened)
            }
        }
        PatternKind::Tuple(subpats) => {
            if subpats.is_empty() && matches!(peeled, Type::Unit) {
                return DeconstructedPat::Ctor {
                    ctor: Ctor::Unit,
                    fields: Vec::new(),
                };
            }
            let elem_tys: Vec<Type> = match peeled {
                Type::Tuple(ts) => ts.clone(),
                _ => vec![Type::Error; subpats.len()],
            };
            let fields = subpats
                .iter()
                .enumerate()
                .map(|(i, sp)| {
                    let ft = elem_tys.get(i).unwrap_or(&Type::Error);
                    deconstruct_pattern(ctx, sp, ft)
                })
                .collect();
            DeconstructedPat::Ctor {
                ctor: Ctor::Tuple(subpats.len()),
                fields,
            }
        }
        PatternKind::Slice(subpats) => {
            let elem_ty = match peeled {
                Type::Array { elem, .. } | Type::Slice(elem) => elem.as_ref().clone(),
                _ => Type::Error,
            };
            let fields = subpats
                .iter()
                .map(|sp| deconstruct_pattern(ctx, sp, &elem_ty))
                .collect();
            DeconstructedPat::Ctor {
                ctor: Ctor::Slice(subpats.len()),
                fields,
            }
        }
        PatternKind::Path(segments) => {
            let last = segments.last().map(|s| s.as_str()).unwrap_or("");
            if let Some(variants) = enum_variants_for_type(ctx, peeled) {
                if let Some(v) = variants.iter().find(|v| v.variant_name == last) {
                    return DeconstructedPat::Ctor {
                        ctor: Ctor::EnumVariant {
                            enum_name: v.enum_name.clone(),
                            variant_name: v.variant_name.clone(),
                            is_struct: v.is_struct,
                            field_names: v.field_names.clone(),
                            arity: v.field_tys.len(),
                        },
                        fields: vec![DeconstructedPat::Wildcard; v.field_tys.len()],
                    };
                }
            }
            DeconstructedPat::Wildcard
        }
        PatternKind::TupleVariant { path, fields: args } => {
            let target = path.last().map(|s| s.as_str()).unwrap_or("");
            if let Some(variants) = enum_variants_for_type(ctx, peeled) {
                if let Some(v) = variants.iter().find(|v| v.variant_name == target) {
                    let mut sub = Vec::with_capacity(v.field_tys.len());
                    for (i, ft) in v.field_tys.iter().enumerate() {
                        if let Some(arg) = args.get(i) {
                            sub.push(deconstruct_pattern(ctx, arg, ft));
                        } else {
                            sub.push(DeconstructedPat::Wildcard);
                        }
                    }
                    return DeconstructedPat::Ctor {
                        ctor: Ctor::EnumVariant {
                            enum_name: v.enum_name.clone(),
                            variant_name: v.variant_name.clone(),
                            is_struct: v.is_struct,
                            field_names: v.field_names.clone(),
                            arity: v.field_tys.len(),
                        },
                        fields: sub,
                    };
                }
            }
            // Tuple struct pattern (e.g. `UserId(x)`)
            if let Type::Struct(sname) = peeled {
                if let Some(st) = ctx.structs.get(sname) {
                    let mut sub = Vec::with_capacity(st.fields.len());
                    for (i, (_, ft)) in st.fields.iter().enumerate() {
                        if let Some(arg) = args.get(i) {
                            sub.push(deconstruct_pattern(ctx, arg, ft));
                        } else {
                            sub.push(DeconstructedPat::Wildcard);
                        }
                    }
                    return DeconstructedPat::Ctor {
                        ctor: Ctor::Struct {
                            name: st.name.clone(),
                            is_tuple: true,
                            field_names: st.fields.iter().map(|(n, _)| n.clone()).collect(),
                        },
                        fields: sub,
                    };
                }
            }
            DeconstructedPat::Wildcard
        }
        PatternKind::StructVariant {
            path,
            fields: pat_fields,
            ..
        } => {
            let target = path.last().map(|s| s.as_str()).unwrap_or("");
            // First check if scrutinee is a struct
            if let Type::Struct(sname) = peeled {
                if let Some(st) = ctx.structs.get(sname) {
                    let mut sub = Vec::with_capacity(st.fields.len());
                    for (fname, fty) in &st.fields {
                        if let Some((_, opt_sub)) = pat_fields.iter().find(|(n, _)| n == fname) {
                            match opt_sub {
                                Some(sp) => sub.push(deconstruct_pattern(ctx, sp, fty)),
                                None => sub.push(DeconstructedPat::Wildcard),
                            }
                        } else {
                            sub.push(DeconstructedPat::Wildcard);
                        }
                    }
                    return DeconstructedPat::Ctor {
                        ctor: Ctor::Struct {
                            name: st.name.clone(),
                            is_tuple: false,
                            field_names: st.fields.iter().map(|(n, _)| n.clone()).collect(),
                        },
                        fields: sub,
                    };
                }
            }
            // Otherwise check if scrutinee is an enum struct variant
            if let Some(variants) = enum_variants_for_type(ctx, peeled) {
                if let Some(v) = variants.iter().find(|v| v.variant_name == target) {
                    let mut sub = Vec::with_capacity(v.field_tys.len());
                    for (fname, fty) in v.field_names.iter().zip(v.field_tys.iter()) {
                        if let Some((_, opt_sub)) = pat_fields.iter().find(|(n, _)| n == fname) {
                            match opt_sub {
                                Some(sp) => sub.push(deconstruct_pattern(ctx, sp, fty)),
                                None => sub.push(DeconstructedPat::Wildcard),
                            }
                        } else {
                            sub.push(DeconstructedPat::Wildcard);
                        }
                    }
                    return DeconstructedPat::Ctor {
                        ctor: Ctor::EnumVariant {
                            enum_name: v.enum_name.clone(),
                            variant_name: v.variant_name.clone(),
                            is_struct: true,
                            field_names: v.field_names.clone(),
                            arity: v.field_tys.len(),
                        },
                        fields: sub,
                    };
                }
            }
            DeconstructedPat::Wildcard
        }
    }
}

fn ctor_field_types(ctx: &ExhaustivenessCtx<'_>, ctor: &Ctor, ty: &Type) -> Vec<Type> {
    let peeled = peel_refs(ty);
    match ctor {
        Ctor::EnumVariant { variant_name, .. } => {
            if let Some(variants) = enum_variants_for_type(ctx, peeled) {
                if let Some(v) = variants.iter().find(|v| v.variant_name == *variant_name) {
                    return v.field_tys.clone();
                }
            }
            vec![Type::Error; ctor.arity()]
        }
        Ctor::Struct { name, .. } => {
            if let Some(st) = ctx.structs.get(name) {
                return st.fields.iter().map(|(_, t)| t.clone()).collect();
            }
            vec![Type::Error; ctor.arity()]
        }
        Ctor::Tuple(n) => match peeled {
            Type::Tuple(ts) => ts.clone(),
            _ => vec![Type::Error; *n],
        },
        Ctor::Slice(n) => {
            let elem = match peeled {
                Type::Array { elem, .. } | Type::Slice(elem) => elem.as_ref().clone(),
                _ => Type::Error,
            };
            vec![elem; *n]
        }
        _ => Vec::new(),
    }
}

fn specialize_row(row: &[DeconstructedPat], ctor: &Ctor) -> Vec<Vec<DeconstructedPat>> {
    let Some((first, rest)) = row.split_first() else {
        return Vec::new();
    };
    match first {
        DeconstructedPat::Empty => Vec::new(),
        DeconstructedPat::Wildcard => {
            let mut out = Vec::with_capacity(ctor.arity() + rest.len());
            for _ in 0..ctor.arity() {
                out.push(DeconstructedPat::Wildcard);
            }
            out.extend_from_slice(rest);
            vec![out]
        }
        DeconstructedPat::Or(alts) => {
            let mut results = Vec::new();
            for alt in alts {
                let mut expanded = Vec::with_capacity(row.len());
                expanded.push(alt.clone());
                expanded.extend_from_slice(rest);
                results.extend(specialize_row(&expanded, ctor));
            }
            results
        }
        DeconstructedPat::Ctor {
            ctor: row_ctor,
            fields,
        } => {
            if row_ctor.matches(ctor) {
                let mut out = Vec::with_capacity(ctor.arity() + rest.len());
                for i in 0..ctor.arity() {
                    out.push(
                        fields
                            .get(i)
                            .cloned()
                            .unwrap_or(DeconstructedPat::Wildcard),
                    );
                }
                out.extend_from_slice(rest);
                vec![out]
            } else {
                Vec::new()
            }
        }
    }
}

fn specialize_matrix(matrix: &[Vec<DeconstructedPat>], ctor: &Ctor) -> Vec<Vec<DeconstructedPat>> {
    let mut out = Vec::new();
    for row in matrix {
        out.extend(specialize_row(row, ctor));
    }
    out
}

fn default_row(row: &[DeconstructedPat]) -> Vec<Vec<DeconstructedPat>> {
    let Some((first, rest)) = row.split_first() else {
        return Vec::new();
    };
    match first {
        DeconstructedPat::Wildcard => vec![rest.to_vec()],
        DeconstructedPat::Or(alts) => {
            let mut out = Vec::new();
            for alt in alts {
                let mut expanded = Vec::with_capacity(row.len());
                expanded.push(alt.clone());
                expanded.extend_from_slice(rest);
                out.extend(default_row(&expanded));
            }
            out
        }
        DeconstructedPat::Ctor { .. } | DeconstructedPat::Empty => Vec::new(),
    }
}

fn default_matrix(matrix: &[Vec<DeconstructedPat>]) -> Vec<Vec<DeconstructedPat>> {
    let mut out = Vec::new();
    for row in matrix {
        out.extend(default_row(row));
    }
    out
}

fn collect_head_ctors(pat: &DeconstructedPat, out: &mut Vec<Ctor>) {
    match pat {
        DeconstructedPat::Wildcard | DeconstructedPat::Empty => {}
        DeconstructedPat::Or(alts) => {
            for a in alts {
                collect_head_ctors(a, out);
            }
        }
        DeconstructedPat::Ctor { ctor, .. } => {
            if !out.iter().any(|c| c == ctor) {
                out.push(ctor.clone());
            }
        }
    }
}

/// Splits integer ranges appearing in column 0 over `[min, max]` into elementary disjoint intervals,
/// returning `(covered_intervals, uncovered_gaps)`.
fn split_int_ranges(ctors: &[Ctor], min: i128, max: i128) -> (Vec<(i128, i128)>, Vec<(i128, i128)>) {
    let mut intervals: Vec<(i128, i128)> = Vec::new();
    for c in ctors {
        if let Ctor::IntRange(lo, hi) = *c {
            let a = lo.max(min);
            let b = hi.min(max);
            if a <= b {
                intervals.push((a, b));
            }
        }
    }
    if intervals.is_empty() {
        return (Vec::new(), vec![(min, max)]);
    }

    // Collect boundary points to form elementary intervals.
    let mut points: Vec<i128> = Vec::new();
    for &(a, b) in &intervals {
        points.push(a);
        if b < max {
            points.push(b + 1);
        }
    }
    points.sort_unstable();
    points.dedup();

    // Merge intervals to find uncovered gaps cleanly.
    intervals.sort_unstable();
    let mut merged: Vec<(i128, i128)> = Vec::new();
    for (a, b) in intervals {
        if let Some(last) = merged.last_mut() {
            if a <= last.1.saturating_add(1) {
                last.1 = last.1.max(b);
                continue;
            }
        }
        merged.push((a, b));
    }

    let mut gaps = Vec::new();
    let mut cursor = min;
    for &(a, b) in &merged {
        if cursor < a {
            gaps.push((cursor, a - 1));
        }
        if b == max {
            cursor = max;
            break;
        }
        cursor = b + 1;
    }
    if merged.last().is_none_or(|&(_, b)| b < max) {
        gaps.push((cursor, max));
    }

    // Build elementary covered intervals from `points`
    let mut elementary = Vec::new();
    for w in points.windows(2) {
        let lo = w[0];
        let hi = w[1] - 1;
        if merged.iter().any(|&(a, b)| a <= lo && hi <= b) {
            elementary.push((lo, hi));
        }
    }
    if let Some(&last_pt) = points.last() {
        if let Some(&(_, last_hi)) = merged.last() {
            if last_pt <= last_hi {
                elementary.push((last_pt, last_hi));
            }
        }
    }

    (elementary, gaps)
}

enum CtorSplit {
    /// Complete signature: every value of `ty` belongs to one of these constructors.
    Complete(Vec<Ctor>),
    /// Incomplete signature: `missing` contains deterministic uncovered constructors.
    Incomplete { missing: Vec<Ctor> },
}

fn split_constructors(
    ctx: &ExhaustivenessCtx<'_>,
    matrix: &[Vec<DeconstructedPat>],
    ty: &Type,
) -> CtorSplit {
    let mut present = Vec::new();
    for row in matrix {
        if let Some(first) = row.first() {
            collect_head_ctors(first, &mut present);
        }
    }

    let peeled = peel_refs(ty);
    match peeled {
        Type::Never => CtorSplit::Complete(Vec::new()),
        Type::Unit => CtorSplit::Complete(vec![Ctor::Unit]),
        Type::Bool => {
            let has_false = present.iter().any(|c| *c == Ctor::Bool(false));
            let has_true = present.iter().any(|c| *c == Ctor::Bool(true));
            if has_false && has_true {
                CtorSplit::Complete(vec![Ctor::Bool(false), Ctor::Bool(true)])
            } else {
                let mut missing = Vec::new();
                if !has_false {
                    missing.push(Ctor::Bool(false));
                }
                if !has_true {
                    missing.push(Ctor::Bool(true));
                }
                CtorSplit::Incomplete { missing }
            }
        }
        Type::Enum(_)
        | Type::Generic { .. }
            if enum_variants_for_type(ctx, peeled).is_some() =>
        {
            let variants = enum_variants_for_type(ctx, peeled).unwrap();
            let all_ctors: Vec<Ctor> = variants
                .into_iter()
                .map(|v| Ctor::EnumVariant {
                    enum_name: v.enum_name,
                    variant_name: v.variant_name,
                    is_struct: v.is_struct,
                    field_names: v.field_names,
                    arity: v.field_tys.len(),
                })
                .collect();
            let missing: Vec<Ctor> = all_ctors
                .iter()
                .filter(|c| !present.iter().any(|p| p.matches(c)))
                .cloned()
                .collect();
            if missing.is_empty() {
                CtorSplit::Complete(all_ctors)
            } else {
                CtorSplit::Incomplete { missing }
            }
        }
        Type::Struct(sname) => {
            if let Some(st) = ctx.structs.get(sname) {
                let is_tuple = ctx
                    .env
                    .is_some_and(|e| e.struct_is_tuple.get(sname) == Some(&true));
                let ctor = Ctor::Struct {
                    name: st.name.clone(),
                    is_tuple,
                    field_names: st.fields.iter().map(|(n, _)| n.clone()).collect(),
                };
                if present.iter().any(|p| p.matches(&ctor)) {
                    CtorSplit::Complete(vec![ctor])
                } else {
                    CtorSplit::Incomplete {
                        missing: vec![ctor],
                    }
                }
            } else {
                CtorSplit::Incomplete {
                    missing: vec![Ctor::NonExhaustive],
                }
            }
        }
        Type::Tuple(elems) => {
            let ctor = Ctor::Tuple(elems.len());
            if present.iter().any(|p| p.matches(&ctor)) {
                CtorSplit::Complete(vec![ctor])
            } else {
                CtorSplit::Incomplete {
                    missing: vec![ctor],
                }
            }
        }
        Type::Array { len, .. } => {
            let ctor = Ctor::Slice(*len);
            if present.iter().any(|p| p.matches(&ctor)) {
                CtorSplit::Complete(vec![ctor])
            } else {
                CtorSplit::Incomplete {
                    missing: vec![ctor],
                }
            }
        }
        _ if int_domain(peeled).is_some() => {
            let (min, max) = int_domain(peeled).unwrap();
            let (elementary, gaps) = split_int_ranges(&present, min, max);
            if gaps.is_empty() {
                CtorSplit::Complete(
                    elementary
                        .into_iter()
                        .map(|(a, b)| Ctor::IntRange(a, b))
                        .collect(),
                )
            } else {
                let missing = gaps
                    .into_iter()
                    .take(MAX_WITNESSES)
                    .map(|(a, b)| Ctor::IntRange(a, b))
                    .collect();
                CtorSplit::Incomplete { missing }
            }
        }
        _ => CtorSplit::Incomplete {
            missing: vec![Ctor::NonExhaustive],
        },
    }
}

/// Returns `true` if `vec` is useful (reachable) given `matrix`.
fn is_useful(
    ctx: &ExhaustivenessCtx<'_>,
    matrix: &[Vec<DeconstructedPat>],
    vec: &[DeconstructedPat],
    col_tys: &[Type],
    depth: usize,
) -> bool {
    if depth >= MAX_DEPTH {
        return true;
    }
    if vec.is_empty() {
        return matrix.is_empty();
    }
    let first = &vec[0];
    let rest = &vec[1..];
    let col0_ty = &col_tys[0];
    let rest_tys = &col_tys[1..];

    match first {
        DeconstructedPat::Empty => false,
        DeconstructedPat::Or(alts) => {
            let mut acc_matrix = matrix.to_vec();
            let mut any_useful = false;
            for alt in alts {
                let mut expanded = Vec::with_capacity(vec.len());
                expanded.push(alt.clone());
                expanded.extend_from_slice(rest);
                if is_useful(ctx, &acc_matrix, &expanded, col_tys, depth + 1) {
                    any_useful = true;
                }
                acc_matrix.push(expanded);
            }
            any_useful
        }
        DeconstructedPat::Ctor { ctor, fields } => {
            // For an integer range, split it against ranges in `matrix` so partial coverage
            // (e.g. `1..=5` followed by `3..=7`) is handled accurately.
            if let Ctor::IntRange(lo, hi) = *ctor {
                let mut mat_ctors = Vec::new();
                for row in matrix {
                    if let Some(f) = row.first() {
                        collect_head_ctors(f, &mut mat_ctors);
                    }
                }
                let (elementary, gaps) = split_int_ranges(&mat_ctors, lo, hi);
                // Any uncovered gap in [lo, hi] is checked against the default matrix.
                if !gaps.is_empty() {
                    let def = default_matrix(matrix);
                    if is_useful(ctx, &def, rest, rest_tys, depth + 1) {
                        return true;
                    }
                }
                for (a, b) in elementary {
                    let sub_ctor = Ctor::IntRange(a, b);
                    let spec_mat = specialize_matrix(matrix, &sub_ctor);
                    if is_useful(ctx, &spec_mat, rest, rest_tys, depth + 1) {
                        return true;
                    }
                }
                return false;
            }

            let spec_mat = specialize_matrix(matrix, ctor);
            let field_tys = ctor_field_types(ctx, ctor, col0_ty);
            let mut new_vec = Vec::with_capacity(ctor.arity() + rest.len());
            for i in 0..ctor.arity() {
                new_vec.push(
                    fields
                        .get(i)
                        .cloned()
                        .unwrap_or(DeconstructedPat::Wildcard),
                );
            }
            new_vec.extend_from_slice(rest);
            let mut new_tys = field_tys;
            new_tys.extend_from_slice(rest_tys);
            is_useful(ctx, &spec_mat, &new_vec, &new_tys, depth + 1)
        }
        DeconstructedPat::Wildcard => match split_constructors(ctx, matrix, col0_ty) {
            CtorSplit::Complete(ctors) => {
                for ctor in &ctors {
                    let spec_mat = specialize_matrix(matrix, ctor);
                    let field_tys = ctor_field_types(ctx, ctor, col0_ty);
                    let mut new_vec = vec![DeconstructedPat::Wildcard; ctor.arity()];
                    new_vec.extend_from_slice(rest);
                    let mut new_tys = field_tys;
                    new_tys.extend_from_slice(rest_tys);
                    if is_useful(ctx, &spec_mat, &new_vec, &new_tys, depth + 1) {
                        return true;
                    }
                }
                false
            }
            CtorSplit::Incomplete { .. } => {
                let def = default_matrix(matrix);
                is_useful(ctx, &def, rest, rest_tys, depth + 1)
            }
        },
    }
}

/// Computes up to `limit` deterministic counterexample witness rows (each of length `col_tys.len()`)
/// that are NOT covered by `matrix`.
fn find_witnesses(
    ctx: &ExhaustivenessCtx<'_>,
    matrix: &[Vec<DeconstructedPat>],
    col_tys: &[Type],
    limit: usize,
    depth: usize,
) -> Vec<Vec<Witness>> {
    if limit == 0 || depth >= MAX_DEPTH {
        return Vec::new();
    }
    if col_tys.is_empty() {
        return if matrix.is_empty() {
            vec![Vec::new()]
        } else {
            Vec::new()
        };
    }

    let col0_ty = &col_tys[0];
    let rest_tys = &col_tys[1..];

    let mut results = Vec::new();
    match split_constructors(ctx, matrix, col0_ty) {
        CtorSplit::Complete(ctors) => {
            for ctor in ctors {
                if results.len() >= limit {
                    break;
                }
                let spec_mat = specialize_matrix(matrix, &ctor);
                let field_tys = ctor_field_types(ctx, &ctor, col0_ty);
                let arity = ctor.arity();
                let mut new_tys = field_tys;
                new_tys.extend_from_slice(rest_tys);

                let remaining = limit - results.len();
                let sub_witnesses = find_witnesses(ctx, &spec_mat, &new_tys, remaining, depth + 1);
                for mut sw in sub_witnesses {
                    let rest_w = sw.split_off(arity);
                    let mut row_w = Vec::with_capacity(1 + rest_w.len());
                    row_w.push(Witness {
                        ctor: Some(ctor.clone()),
                        fields: sw,
                    });
                    row_w.extend(rest_w);
                    results.push(row_w);
                }
            }
        }
        CtorSplit::Incomplete { missing } => {
            let def = default_matrix(matrix);
            let rest_witnesses = find_witnesses(ctx, &def, rest_tys, limit, depth + 1);
            if rest_witnesses.is_empty() {
                return Vec::new();
            }
            let has_explicit_ctors = matrix.iter().any(|r| {
                r.first().is_some_and(|p| match p {
                    DeconstructedPat::Wildcard | DeconstructedPat::Empty => false,
                    _ => true,
                })
            });
            for mctor in missing {
                if results.len() >= limit {
                    break;
                }
                let head_w = if !has_explicit_ctors
                    && matches!(
                        mctor,
                        Ctor::NonExhaustive | Ctor::Struct { .. } | Ctor::Tuple(_) | Ctor::Slice(_)
                    )
                {
                    Witness::wildcard()
                } else {
                    Witness {
                        ctor: Some(mctor.clone()),
                        fields: vec![Witness::wildcard(); mctor.arity()],
                    }
                };
                for rw in &rest_witnesses {
                    if results.len() >= limit {
                        break;
                    }
                    let mut row_w = Vec::with_capacity(1 + rw.len());
                    row_w.push(head_w.clone());
                    row_w.extend(rw.iter().cloned());
                    results.push(row_w);
                }
            }
        }
    }
    results
}

/// Runs Maranget exhaustiveness and reachability checking on a `match` expression.
/// Appends any non-exhaustive error (`E0244`) to `errors` and unreachable arm warnings (`W0732`)
/// to `warnings`.
pub fn check_match_exhaustiveness(
    ctx: &ExhaustivenessCtx<'_>,
    scrut_ty: &Type,
    arms: &[MatchArm],
    span: Span,
    errors: &mut Vec<Diagnostic>,
    warnings: &mut Vec<Diagnostic>,
) {
    if scrut_ty.is_error() {
        return;
    }

    let col_tys = [scrut_ty.clone()];
    let mut matrix: Vec<Vec<DeconstructedPat>> = Vec::new();

    for arm in arms {
        let pat = deconstruct_pattern(ctx, &arm.pat, scrut_ty);
        let row = vec![pat];
        if !is_useful(ctx, &matrix, &row, &col_tys, 0) {
            warnings.push(
                Diagnostic::warning("W0732", "unreachable pattern", arm.pat.span)
                    .with_primary_label("this pattern is already covered by earlier arms"),
            );
        }
        // Guarded arms are refutable and do NOT contribute to exhaustiveness or shadow later arms.
        if arm.guard.is_none() {
            matrix.push(row);
        }
    }

    let witnesses = find_witnesses(ctx, &matrix, &col_tys, MAX_WITNESSES, 0);
    if !witnesses.is_empty() {
        let formatted: Vec<String> = witnesses
            .iter()
            .filter_map(|w| w.first().map(Witness::format))
            .collect();
        let mut deduped = Vec::new();
        for f in formatted {
            if !deduped.contains(&f) {
                deduped.push(f);
            }
        }
        errors.push(
            Diagnostic::error(
                "E0244",
                format!(
                    "non-exhaustive `match` on `{}`: missing pattern(s) {}",
                    scrut_ty,
                    deduped.join(", ")
                ),
                span,
            )
            .with_primary_label(format!("pattern(s) `{}` not covered", deduped.join("`, `"))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EnumVariantInfo, StructInfo};
    use ichor_ast::{Expr, ExprKind, LocalExprId, ModuleId, StructAttrs};

    fn dummy_expr() -> Expr {
        Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(0),
            kind: ExprKind::IntLit(0),
            span: Span::dummy(),
        }
    }

    fn arm(pat: PatternKind, guard: bool) -> MatchArm {
        MatchArm {
            pat: Pattern {
                kind: pat,
                span: Span::dummy(),
            },
            guard: if guard { Some(dummy_expr()) } else { None },
            body: dummy_expr(),
            span: Span::dummy(),
        }
    }

    fn make_env_with_nested_enums() -> (HashMap<String, StructInfo>, TypeEnv) {
        let mut structs = HashMap::new();
        structs.insert(
            "Point".to_string(),
            StructInfo {
                name: "Point".to_string(),
                attrs: StructAttrs::default(),
                fields: vec![
                    ("x".to_string(), Type::Bool),
                    ("y".to_string(), Type::Bool),
                ],
                field_spans: HashMap::new(),
                span: Span::dummy(),
            },
        );

        let mut env = TypeEnv::default();
        env.enums.insert(
            "Inner".to_string(),
            EnumInfo {
                name: "Inner".to_string(),
                generics: Vec::new(),
                variants: vec![
                    EnumVariantInfo {
                        name: "A".to_string(),
                        tag: 0,
                        fields: Vec::new(),
                        tuple_fields: Vec::new(),
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: false,
                    },
                    EnumVariantInfo {
                        name: "B".to_string(),
                        tag: 1,
                        fields: Vec::new(),
                        tuple_fields: Vec::new(),
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: false,
                    },
                ],
                span: Span::dummy(),
            },
        );
        env.enums.insert(
            "Outer".to_string(),
            EnumInfo {
                name: "Outer".to_string(),
                generics: Vec::new(),
                variants: vec![
                    EnumVariantInfo {
                        name: "Wrap".to_string(),
                        tag: 0,
                        fields: vec![("0".to_string(), Type::Enum("Inner".to_string()))],
                        tuple_fields: vec![Type::Enum("Inner".to_string())],
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: true,
                    },
                    EnumVariantInfo {
                        name: "Empty".to_string(),
                        tag: 1,
                        fields: Vec::new(),
                        tuple_fields: Vec::new(),
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: false,
                    },
                ],
                span: Span::dummy(),
            },
        );
        (structs, env)
    }

    #[test]
    fn nested_enum_non_exhaustive_reports_witness() {
        let (structs, env) = make_env_with_nested_enums();
        let ctx = ExhaustivenessCtx {
            structs: &structs,
            env: Some(&env),
        };
        let arms = vec![
            arm(
                PatternKind::TupleVariant {
                    path: vec!["Outer".into(), "Wrap".into()],
                    fields: vec![Pattern {
                        kind: PatternKind::Path(vec!["Inner".into(), "A".into()]),
                        span: Span::dummy(),
                    }],
                },
                false,
            ),
            arm(
                PatternKind::Path(vec!["Outer".into(), "Empty".into()]),
                false,
            ),
        ];
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        check_match_exhaustiveness(
            &ctx,
            &Type::Enum("Outer".into()),
            &arms,
            Span::dummy(),
            &mut errors,
            &mut warnings,
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, "E0244");
        assert!(
            errors[0].message.contains("Outer::Wrap(Inner::B)"),
            "unexpected message: {}",
            errors[0].message
        );
        assert!(warnings.is_empty());
    }

    #[test]
    fn nested_struct_exhaustive_and_unreachable_warning() {
        let (structs, env) = make_env_with_nested_enums();
        let ctx = ExhaustivenessCtx {
            structs: &structs,
            env: Some(&env),
        };
        let arms = vec![
            arm(
                PatternKind::StructVariant {
                    path: vec!["Point".into()],
                    fields: vec![(
                        "x".into(),
                        Some(Pattern {
                            kind: PatternKind::BoolLit(true),
                            span: Span::dummy(),
                        }),
                    )],
                    has_rest: true,
                },
                false,
            ),
            arm(
                PatternKind::StructVariant {
                    path: vec!["Point".into()],
                    fields: vec![(
                        "x".into(),
                        Some(Pattern {
                            kind: PatternKind::BoolLit(false),
                            span: Span::dummy(),
                        }),
                    )],
                    has_rest: true,
                },
                false,
            ),
            arm(PatternKind::Wildcard, false),
        ];
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        check_match_exhaustiveness(
            &ctx,
            &Type::Struct("Point".into()),
            &arms,
            Span::dummy(),
            &mut errors,
            &mut warnings,
        );
        assert!(errors.is_empty(), "unexpected errors: {:?}", errors);
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].code, "W0732");
    }

    #[test]
    fn guarded_arm_is_refutable_and_does_not_cover() {
        let (structs, env) = make_env_with_nested_enums();
        let ctx = ExhaustivenessCtx {
            structs: &structs,
            env: Some(&env),
        };
        let arms = vec![
            arm(PatternKind::BoolLit(true), true),
            arm(PatternKind::BoolLit(false), false),
        ];
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        check_match_exhaustiveness(
            &ctx,
            &Type::Bool,
            &arms,
            Span::dummy(),
            &mut errors,
            &mut warnings,
        );
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].code, "E0244");
        assert!(errors[0].message.contains("true"));
    }

    #[test]
    fn int_range_full_u8_coverage_is_exhaustive() {
        let (structs, env) = make_env_with_nested_enums();
        let ctx = ExhaustivenessCtx {
            structs: &structs,
            env: Some(&env),
        };
        let arms = vec![
            arm(
                PatternKind::Range {
                    start: 0,
                    end: 127,
                    inclusive: true,
                },
                false,
            ),
            arm(
                PatternKind::Range {
                    start: 128,
                    end: 255,
                    inclusive: true,
                },
                false,
            ),
        ];
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        check_match_exhaustiveness(
            &ctx,
            &Type::U8,
            &arms,
            Span::dummy(),
            &mut errors,
            &mut warnings,
        );
        assert!(errors.is_empty(), "unexpected errors: {:?}", errors);
        assert!(warnings.is_empty());
    }
}
