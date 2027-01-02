pub mod async_lower;
mod dom;
mod gvn;
mod match_tree;
pub mod opt;
mod sccp;
mod ssa;
pub mod traps;

use std::collections::HashMap;
use std::fmt;

use ichor_ast::*;
use ichor_typeck::{StructInfo, Type, TypedProgram};

pub type LocalId = usize;
pub type BlockId = usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypeLayout {
    pub size: usize,
    pub align: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldLayout {
    pub name: String,
    pub ty: Type,
    pub offset: usize,
    pub size: usize,
    pub align: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructLayout {
    pub name: String,
    pub repr: ReprKind,
    pub explicit_align: Option<usize>,
    pub layout_soa: bool,
    pub size: usize,
    pub align: usize,
    pub padding_bytes: usize,
    pub fields: Vec<FieldLayout>,
}

/// Ownership and aliasing metadata preserved from the Ichor frontend for backend optimization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AliasMeta {
    pub noalias: bool,
    pub readonly: bool,
    pub nonnull: bool,
    pub dereferenceable_bytes: Option<usize>,
    pub is_owned_heap: bool,
}

#[derive(Debug, Clone)]
pub struct MirExternFn {
    pub abi: String,
    pub name: String,
    pub params: Vec<Type>,
    pub return_type: Type,
}

#[derive(Debug, Clone)]
pub struct MirStatic {
    pub name: String,
    pub mutable: bool,
    pub ty: Type,
    pub init_int: i64,
    pub init_float: f64,
    pub init_bool: bool,
}

#[derive(Debug, Clone)]
pub struct MirProgram {
    pub structs: Vec<StructInfo>,
    pub layouts: HashMap<String, StructLayout>,
    pub extern_fns: Vec<MirExternFn>,
    pub statics: Vec<MirStatic>,
    pub functions: Vec<MirFunction>,
}

#[derive(Debug, Clone)]
pub struct MirFunction {
    pub name: String,
    pub params: Vec<LocalId>,
    pub return_type: Type,
    pub multiversion: Option<Vec<String>>,
    pub fast_math: bool,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<BasicBlock>,
}

#[derive(Debug, Clone)]
pub struct LocalDecl {
    pub id: LocalId,
    pub name: String,
    pub ty: Type,
    pub alias: AliasMeta,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub stmts: Vec<MirStmt>,
    pub terminator: Terminator,
    pub is_loop_header: bool,
    pub loop_latch_target: Option<BlockId>,
}

#[derive(Debug, Clone)]
pub enum MirStmt {
    Assign(Place, Rvalue),
    Call {
        dest: Option<LocalId>,
        callee: String,
        args: Vec<Operand>,
    },
    CallIndirect {
        dest: Option<LocalId>,
        callee: Operand,
        args: Vec<Operand>,
    },
    SimdStore {
        base_ptr: Operand,
        offset: Operand,
        mask: Option<Operand>,
        value: Operand,
        arr_len: usize,
        vec_ty: Type,
    },
    BoundsCheck {
        index: Operand,
        len: usize,
    },
    Drop {
        place: Place,
        ty: Type,
        shallow: bool,
    },
}

#[derive(Debug, Clone)]
pub enum Place {
    Local(LocalId),
    Static(String),
    Deref(LocalId),
    Field {
        base: Box<Place>,
        struct_name: String,
        field: String,
        through_ptr: bool,
    },
    Index {
        base: Box<Place>,
        index: Box<Operand>,
        through_ptr: bool,
        array_len: Option<usize>,
    },
}

#[derive(Debug, Clone)]
pub enum Operand {
    ConstInt(i64, Type),
    ConstFloat(f64, Type),
    ConstBool(bool),
    ConstStr(String),
    ConstCStr(String),
    FnAddr(String),
    Unit,
    Copy(Place),
    Move(LocalId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimdReduceOp {
    Add,
    Mul,
    Min,
    Max,
    And,
    Or,
    Xor,
}

#[derive(Debug, Clone)]
pub enum SimdOp {
    Splat {
        value: Operand,
        vec_ty: Type,
    },
    FromArray {
        array: Operand,
        vec_ty: Type,
    },
    ToArray {
        vector: Operand,
        vec_ty: Type,
    },
    Extract {
        vector: Operand,
        lane: Operand,
        vec_ty: Type,
    },
    Insert {
        vector: Operand,
        lane: Operand,
        value: Operand,
        vec_ty: Type,
    },
    Fma {
        a: Operand,
        b: Operand,
        c: Operand,
        vec_ty: Type,
    },
    Cmp {
        op: BinaryOp,
        lhs: Operand,
        rhs: Operand,
        vec_ty: Type,
    },
    Select {
        mask: Operand,
        on_true: Operand,
        on_false: Operand,
        vec_ty: Type,
    },
    MaskAny {
        mask: Operand,
        lanes: usize,
    },
    MaskAll {
        mask: Operand,
        lanes: usize,
    },
    MaskBitmask {
        mask: Operand,
        lanes: usize,
    },
    Reduce {
        op: SimdReduceOp,
        vector: Operand,
        vec_ty: Type,
    },
    Shuffle {
        a: Operand,
        b: Operand,
        indices: Vec<i32>,
        vec_ty: Type,
    },
    Load {
        base_ptr: Operand,
        offset: Operand,
        arr_len: usize,
        vec_ty: Type,
    },
    MaskedLoad {
        base_ptr: Operand,
        offset: Operand,
        mask: Operand,
        default: Operand,
        arr_len: usize,
        vec_ty: Type,
    },
    CpuFeature(String),
}

#[derive(Debug, Clone)]
pub enum Rvalue {
    Use(Operand),
    Unary(UnaryOp, Operand),
    Binary(BinaryOp, Operand, Operand),
    Ref {
        mutable: bool,
        place: Place,
    },
    Cast(Operand, Type),
    BoxNew {
        value: Operand,
        inner_ty: Type,
    },
    StructInit {
        name: String,
        fields: Vec<(String, Operand)>,
    },
    ArrayInit {
        elems: Vec<Operand>,
        elem_ty: Type,
    },
    ArrayRepeat {
        value: Operand,
        len: usize,
        elem_ty: Type,
    },
    SimdOp(Box<SimdOp>),
}

#[derive(Debug, Clone)]
pub enum Terminator {
    Goto(BlockId),
    Branch {
        cond: Operand,
        then_bb: BlockId,
        else_bb: BlockId,
    },
    Return(Option<Operand>),
    Unreachable,
    Trap,
}

fn resolve_named_type_for_mir(name: &str) -> Type {
    match name {
        "i8" => Type::I8,
        "u8" => Type::U8,
        "i16" => Type::I16,
        "u16" => Type::U16,
        "i32" => Type::I32,
        "u32" => Type::U32,
        "i64" => Type::I64,
        "u64" => Type::U64,
        "f32" => Type::F32,
        "f64" => Type::F64,
        "bool" => Type::Bool,
        "char" => Type::Char,
        "str" => Type::Str,
        other => Type::Struct(other.to_string()),
    }
}

fn resolve_type_expr_for_mir(te: &TypeExpr) -> Type {
    match &te.kind {
        TypeExprKind::Named(n) => resolve_named_type_for_mir(n),
        TypeExprKind::Unit => Type::Unit,
        TypeExprKind::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(resolve_type_expr_for_mir(inner)),
        },
        TypeExprKind::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(resolve_type_expr_for_mir(inner)),
        },
        TypeExprKind::Box(inner) => Type::Box(Box::new(resolve_type_expr_for_mir(inner))),
        TypeExprKind::Slice(inner) => Type::Slice(Box::new(resolve_type_expr_for_mir(inner))),
        TypeExprKind::Array { elem, len } => Type::Array {
            elem: Box::new(resolve_type_expr_for_mir(elem)),
            len: *len,
        },
        TypeExprKind::Simd { elem, lanes } => Type::Simd {
            elem: Box::new(resolve_type_expr_for_mir(elem)),
            lanes: *lanes,
        },
        TypeExprKind::Tuple(elems) => {
            Type::Tuple(elems.iter().map(resolve_type_expr_for_mir).collect())
        }
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => Type::FnPtr {
            params: params.iter().map(resolve_type_expr_for_mir).collect(),
            ret: Box::new(
                ret.as_ref()
                    .map(|r| resolve_type_expr_for_mir(r))
                    .unwrap_or(Type::Unit),
            ),
            effects: Vec::new(),
            is_unsafe: *is_unsafe,
            is_extern: false,
        },
        _ => Type::I64,
    }
}

fn align_up(offset: usize, align: usize) -> usize {
    let a = align.max(1);
    (offset + a - 1) & !(a - 1)
}

/// Computes the deterministic C-compatible size and alignment for a type.
/// Shared by all native backends so memory layout is identical across Cranelift and LLVM.
pub fn layout_of(ty: &Type, structs: &HashMap<String, StructLayout>) -> TypeLayout {
    match ty {
        Type::Ref { inner, .. } if matches!(inner.as_ref(), Type::Slice(_)) => {
            TypeLayout { size: 16, align: 8 }
        }
        Type::I64
        | Type::U64
        | Type::F64
        | Type::Ref { .. }
        | Type::RawPtr { .. }
        | Type::Box(_)
        | Type::FnPtr { .. }
        | Type::Closure { .. }
        | Type::TypeParam(_) => TypeLayout { size: 8, align: 8 },
        Type::I32 | Type::U32 | Type::F32 | Type::Char => TypeLayout { size: 4, align: 4 },
        Type::I16 | Type::U16 => TypeLayout { size: 2, align: 2 },
        Type::I8 | Type::U8 | Type::Bool | Type::Unit | Type::Never | Type::Error => {
            TypeLayout { size: 1, align: 1 }
        }
        Type::Str | Type::Slice(_) | Type::Generic { .. } => {
            TypeLayout { size: 16, align: 8 }
        }
        Type::Tuple(elems) => {
            if elems.is_empty() {
                TypeLayout { size: 1, align: 1 }
            } else {
                let mut offset = 0usize;
                let mut max_align = 1usize;
                for elem in elems {
                    let el = layout_of(elem, structs);
                    max_align = max_align.max(el.align);
                    offset = align_up(offset, el.align) + el.size;
                }
                TypeLayout {
                    size: align_up(offset, max_align).max(1),
                    align: max_align,
                }
            }
        }
        Type::Simd { elem, lanes } => {
            let elem_l = layout_of(elem, structs);
            let total = (elem_l.size * (*lanes)).max(1);
            let align = total.next_power_of_two().min(32);
            TypeLayout { size: total, align }
        }
        Type::Struct(name) | Type::Enum(name) => structs
            .get(name)
            .map(|s| TypeLayout {
                size: s.size,
                align: s.align,
            })
            .unwrap_or(TypeLayout { size: 1, align: 1 }),
        Type::Array { elem, len } => {
            let elem_l = layout_of(elem, structs);
            let stride = align_up(elem_l.size, elem_l.align);
            TypeLayout {
                size: stride * (*len).max(1),
                align: elem_l.align,
            }
        }
    }
}

/// Normalizes `Type::Enum(name)` into `Type::Struct(name)` so all backends lower tagged enums
/// through the existing uniform struct layout & codegen path.
pub fn normalize_mir_type(ty: &Type) -> Type {
    match ty {
        Type::Enum(name) => Type::Struct(name.clone()),
        Type::Ref { mutable, inner } => Type::Ref {
            mutable: *mutable,
            inner: Box::new(normalize_mir_type(inner)),
        },
        Type::RawPtr { mutable, inner } => Type::RawPtr {
            mutable: *mutable,
            inner: Box::new(normalize_mir_type(inner)),
        },
        Type::Box(inner) => Type::Box(Box::new(normalize_mir_type(inner))),
        Type::Array { elem, len } => Type::Array {
            elem: Box::new(normalize_mir_type(elem)),
            len: *len,
        },
        Type::Simd { elem, lanes } => Type::Simd {
            elem: Box::new(normalize_mir_type(elem)),
            lanes: *lanes,
        },
        Type::FnPtr {
            params,
            ret,
            effects,
            is_unsafe,
            is_extern,
        } => Type::FnPtr {
            params: params.iter().map(normalize_mir_type).collect(),
            ret: Box::new(normalize_mir_type(ret)),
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
            params: params.iter().map(normalize_mir_type).collect(),
            ret: Box::new(normalize_mir_type(ret)),
            effects: effects.clone(),
            captures: Box::new(
                captures
                    .iter()
                    .map(|(n, t)| (n.clone(), normalize_mir_type(t)))
                    .collect(),
            ),
        },
        other => other.clone(),
    }
}

/// Computes deterministic struct layouts (handles nested structs via fixed-point iteration).
///
/// - Default (`ReprKind::Ichor`): ABI-free layout that reorders fields by descending alignment,
///   then descending size, then ascending declaration order to eliminate avoidable padding.
/// - `@repr(C)` (`ReprKind::C`): preserves declaration order with C ABI natural alignment.
/// - `@repr(packed)` (`ReprKind::Packed`): preserves declaration order with alignment = 1.
/// - `@align(N)`: raises the struct's alignment to `max(natural_align, N)` and rounds total size
///   up to a multiple of `align`.
pub fn compute_struct_layouts(structs: &[StructInfo]) -> HashMap<String, StructLayout> {
    let mut map: HashMap<String, StructLayout> = HashMap::new();
    // Iterate up to structs.len() + 1 times so nested structs converge regardless of order.
    for _ in 0..=structs.len() {
        let mut changed = false;
        for s in structs {
            let repr = s.attrs.repr;
            let explicit_align = s.attrs.align;

            // Gather (decl_index, name, ty, TypeLayout)
            let mut ordered: Vec<(usize, &String, &Type, TypeLayout)> = s
                .fields
                .iter()
                .enumerate()
                .map(|(idx, (fname, fty))| (idx, fname, fty, layout_of(fty, &map)))
                .collect();

            if repr == ReprKind::Ichor {
                // Deterministic ABI-free ordering:
                // 1. Field alignment descending
                // 2. Field size descending
                // 3. Original declaration index ascending
                ordered.sort_by(|a, b| {
                    b.3.align
                        .cmp(&a.3.align)
                        .then_with(|| b.3.size.cmp(&a.3.size))
                        .then_with(|| a.0.cmp(&b.0))
                });
            }

            let mut offset = 0usize;
            let mut max_align = 1usize;
            let mut sum_field_sizes = 0usize;
            let mut fields = Vec::with_capacity(ordered.len());

            for (_, fname, fty, fl) in ordered {
                let effective_align = if repr == ReprKind::Packed { 1 } else { fl.align };
                offset = align_up(offset, effective_align);
                fields.push(FieldLayout {
                    name: fname.clone(),
                    ty: fty.clone(),
                    offset,
                    size: fl.size,
                    align: effective_align,
                });
                offset += fl.size;
                sum_field_sizes += fl.size;
                max_align = max_align.max(effective_align);
            }

            let struct_align = match explicit_align {
                Some(a) => max_align.max(a),
                None => max_align,
            };
            let total_size = if fields.is_empty() {
                align_up(1, struct_align)
            } else {
                align_up(offset, struct_align).max(1)
            };
            let padding_bytes = total_size.saturating_sub(sum_field_sizes);

            let new_layout = StructLayout {
                name: s.name.clone(),
                repr,
                explicit_align,
                layout_soa: s.attrs.layout_soa,
                size: total_size,
                align: struct_align,
                padding_bytes,
                fields,
            };
            if map.get(&s.name) != Some(&new_layout) {
                map.insert(s.name.clone(), new_layout);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    map
}

/// Formats computed `.ichor` struct layouts in a deterministic, human-readable report
/// for `--emit=layout`.
pub fn format_layouts(mir: &MirProgram) -> String {
    let mut out = String::new();
    let mut names: Vec<&String> = mir.layouts.keys().collect();
    names.sort();
    for name in names {
        let sl = &mir.layouts[name];
        let repr_str = match sl.repr {
            ReprKind::Ichor => "ichor (ABI-free)",
            ReprKind::C => "C",
            ReprKind::Packed => "packed",
        };
        out.push_str(&format!(
            "struct {} [repr={}, layout={}, size={}, align={}, padding={}] {{\n",
            sl.name,
            repr_str,
            if sl.layout_soa { "SoA" } else { "AoS" },
            sl.size,
            sl.align,
            sl.padding_bytes
        ));
        for fl in &sl.fields {
            if sl.layout_soa {
                let col_align = fl.align.max(sl.explicit_align.unwrap_or(1));
                out.push_str(&format!(
                    "  column {}: {} (elem_size={}, col_align={}, aos_offset={})\n",
                    fl.name, fl.ty, fl.size, col_align, fl.offset
                ));
            } else {
                out.push_str(&format!(
                    "  +{:<4} {}: {} (size={}, align={})\n",
                    fl.offset, fl.name, fl.ty, fl.size, fl.align
                ));
            }
        }
        out.push_str("}\n");
    }
    out
}

fn alias_meta_for_type(ty: &Type, layouts: &HashMap<String, StructLayout>) -> AliasMeta {
    match ty {
        Type::Ref {
            mutable: true,
            inner,
        } => AliasMeta {
            noalias: true,
            readonly: false,
            nonnull: true,
            dereferenceable_bytes: Some(layout_of(inner, layouts).size),
            is_owned_heap: false,
        },
        Type::Ref {
            mutable: false,
            inner,
        } => AliasMeta {
            noalias: false,
            readonly: true,
            nonnull: true,
            dereferenceable_bytes: Some(layout_of(inner, layouts).size),
            is_owned_heap: false,
        },
        Type::Box(inner) => AliasMeta {
            noalias: true,
            readonly: false,
            nonnull: true,
            dereferenceable_bytes: Some(layout_of(inner, layouts).size),
            is_owned_heap: true,
        },
        _ => AliasMeta::default(),
    }
}

pub fn lower_program(program: &Program, typed: &TypedProgram) -> MirProgram {
    let program = typed.lowered_program.as_ref().unwrap_or(program);
    let mut structs: Vec<StructInfo> = typed
        .structs
        .values()
        .map(|s| {
            let mut s2 = s.clone();
            s2.fields = s2
                .fields
                .into_iter()
                .map(|(n, t)| (n, normalize_mir_type(&t)))
                .collect();
            s2
        })
        .collect();
    // Synthesize tagged struct representations for every enum
    for einfo in typed.enums.values() {
        let mut fields = vec![("_tag".to_string(), Type::I64)];
        for vinfo in &einfo.variants {
            for (fi, (_, fty)) in vinfo.fields.iter().enumerate() {
                fields.push((format!("_v{}_{}", vinfo.tag, fi), normalize_mir_type(fty)));
            }
        }
        structs.push(StructInfo {
            name: einfo.name.clone(),
            attrs: StructAttrs::default(),
            fields,
            field_spans: HashMap::new(),
            span: einfo.span,
        });
    }
    structs.sort_by(|a, b| a.name.cmp(&b.name));
    let mut layouts = compute_struct_layouts(&structs);

    let mut extern_fns = Vec::new();
    let mut statics = Vec::new();
    for item in &program.items {
        match item {
            Item::ExternFn(ef) => {
                if let Some(sig) = typed.functions.get(&ef.name) {
                    extern_fns.push(MirExternFn {
                        abi: ef.abi.clone(),
                        name: ef.name.clone(),
                        params: sig
                            .params
                            .iter()
                            .map(|(_, _, t)| normalize_mir_type(t))
                            .collect(),
                        return_type: normalize_mir_type(&sig.return_type),
                    });
                }
            }
            Item::Static(st) => {
                if let Some(info) = typed.statics.get(&st.name) {
                    let val = info.init_value.unwrap_or_else(|| {
                        panic!(
                            "ICE: unevaluated initializer for `static {}` reached MIR lowering",
                            st.name
                        )
                    });
                    let (init_int, init_float, init_bool) = val.to_mir_fields();
                    statics.push(MirStatic {
                        name: st.name.clone(),
                        mutable: st.mutable,
                        ty: normalize_mir_type(&info.ty),
                        init_int,
                        init_float,
                        init_bool,
                    });
                }
            }
            Item::Const(c) => {
                if let Some(info) = typed.statics.get(&c.name) {
                    let val = info.init_value.unwrap_or_else(|| {
                        panic!(
                            "ICE: unevaluated initializer for `const {}` reached MIR lowering",
                            c.name
                        )
                    });
                    let (init_int, init_float, init_bool) = val.to_mir_fields();
                    statics.push(MirStatic {
                        name: c.name.clone(),
                        mutable: false,
                        ty: normalize_mir_type(&info.ty),
                        init_int,
                        init_float,
                        init_bool,
                    });
                }
            }
            _ => {}
        }
    }

    let fns: Vec<&FnDef> = program
        .items
        .iter()
        .filter_map(|it| match it {
            Item::Function(f) => Some(f),
            _ => None,
        })
        .collect();

    let fn_def_map: HashMap<&str, &FnDef> = fns.iter().map(|f| (f.name.as_str(), *f)).collect();
    let root_fns: Vec<&FnDef> = fns
        .iter()
        .copied()
        .filter(|f| {
            typed
                .fn_needs
                .get(&f.name)
                .map(|ns| ns.is_empty())
                .unwrap_or(true)
        })
        .collect();

    let mut pending_all: Vec<EffectSpecRequest> = Vec::new();
    let mut functions: Vec<MirFunction> = if root_fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(root_fns.len());
        let chunk_size = root_fns.len().div_ceil(num_threads);
        let chunks_out: Vec<Vec<(MirFunction, Vec<EffectSpecRequest>)>> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in root_fns.chunks(chunk_size) {
                let layouts_ref = &layouts;
                handles.push(scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|f| lower_fn(f, typed, layouts_ref))
                        .collect::<Vec<_>>()
                }));
            }
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect()
        });
        let mut out = Vec::with_capacity(root_fns.len());
        for chunk in chunks_out {
            for (mf, reqs) in chunk {
                out.push(mf);
                pending_all.extend(reqs);
            }
        }
        out
    } else {
        let mut out = Vec::with_capacity(root_fns.len());
        for f in &root_fns {
            let (mf, reqs) = lower_fn(f, typed, &layouts);
            out.push(mf);
            pending_all.extend(reqs);
        }
        out
    };

    // Static monomorphization worklist for `needs` functions specialized per concrete handler tuple
    let mut worklist: std::collections::VecDeque<EffectSpecRequest> = pending_all.into_iter().collect();
    let mut specialized: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut specialized_origins: HashMap<String, String> = HashMap::new();
    while let Some(req) = worklist.pop_front() {
        if req.depth > 32 || !specialized.insert(req.spec_name.clone()) {
            continue;
        }
        if let Some(fdef) = fn_def_map.get(req.fn_name.as_str()) {
            specialized_origins.insert(req.spec_name.clone(), req.fn_name.clone());
            let (mf, more_reqs) = lower_fn_specialized(
                fdef,
                &req.spec_name,
                &req.handler_tuple,
                req.depth,
                typed,
                &layouts,
            );
            functions.push(mf);
            for r in more_reqs {
                worklist.push_back(r);
            }
        }
    }

    async_lower::lower_async_functions(
        &mut structs,
        &mut layouts,
        &mut functions,
        typed,
        &specialized_origins,
    );

    let mut mir = MirProgram {
        structs,
        layouts,
        extern_fns,
        statics,
        functions,
    };
    traps::lower_arithmetic_traps(&mut mir);
    mir
}

pub use opt::MirOptConfig;

/// Performs MIR-level optimizations (constant folding, copy propagation,
/// temporary coalescing, dead store elimination, CFG simplification, range-check elimination,
/// and small-function inlining).
pub fn optimize_mir(mir: &mut MirProgram) {
    opt::optimize_mir(mir);
}

/// Performs MIR-level optimizations with explicit overflow-checking awareness.
/// When `overflow_checks` is true, wrapping constant folding and trapping-unsafe
/// algebraic simplifications are disabled so overflowing expressions trap at runtime.
pub fn optimize_mir_with_options(mir: &mut MirProgram, overflow_checks: bool) {
    opt::optimize_mir_with_options(mir, overflow_checks);
}

/// Performs MIR-level optimizations controlled by `MirOptConfig` (`opt_level` and `overflow_checks`).
pub fn optimize_mir_with_config(mir: &mut MirProgram, config: MirOptConfig) {
    opt::optimize_mir_with_config(mir, config);
}

pub fn prune_unreachable_functions(mir: &mut MirProgram) {
    opt::prune_unreachable_functions(mir);
}

struct LoopTargets {
    continue_bb: BlockId,
    break_bb: BlockId,
    scope_depth: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MirPlaceProj {
    Field(String),
    Deref,
}

#[derive(Debug, Clone)]
enum DropNode {
    /// Leaf droppable value (e.g. `Box<T>` where `T` does not need drop, or `[T; N]`).
    Leaf { flag: LocalId },
    /// `Box<T>` where `T` itself needs drop (`outer_flag` guards shallow `free(box)`).
    Box {
        outer_flag: LocalId,
        inner: Box<DropNode>,
    },
    /// Struct with one or more droppable fields tracked independently.
    Struct {
        struct_name: String,
        fields: Vec<(String, Type, DropNode)>,
    },
}

#[derive(Debug, Clone)]
struct ActiveHandler {
    handler_type: String,
    local_id: Option<LocalId>,
    is_ref: bool,
    is_mutable_ref: bool,
}

fn handler_requires_mut(handler_type: &str, eff_name: &str, typed: &TypedProgram) -> bool {
    typed
        .effect_impls
        .get(&(handler_type.to_string(), eff_name.to_string()))
        .map(|info| info.methods.values().any(|m| m.self_mutable))
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
struct EffectSpecRequest {
    fn_name: String,
    handler_tuple: Vec<(String, String)>,
    spec_name: String,
    depth: usize,
}

fn is_zst_handler(handler_type: &str, typed: &TypedProgram) -> bool {
    typed
        .structs
        .get(handler_type)
        .map(|s| s.fields.is_empty())
        .unwrap_or(false)
}

fn extract_mir_handler_type(ty: &Type) -> Option<String> {
    match ty {
        Type::Struct(n) | Type::Enum(n) | Type::Generic { name: n, .. } => Some(n.clone()),
        Type::Ref { inner, .. } | Type::Box(inner) => extract_mir_handler_type(inner),
        _ => None,
    }
}

fn mangle_effect_spec(fn_name: &str, handler_tuple: &[(String, String)]) -> String {
    let mut s = format!("{}__eff", fn_name);
    for (eff, htype) in handler_tuple {
        s.push_str("__");
        s.push_str(eff);
        s.push('_');
        s.push_str(htype);
    }
    s
}

#[derive(Clone)]
struct TryCatchTarget {
    catch_bb: BlockId,
    err_local: LocalId,
    err_ty: Type,
    scope_depth: usize,
}

struct MirBuilder<'a> {
    typed: &'a TypedProgram,
    layouts: &'a HashMap<String, StructLayout>,
    return_type: Type,
    fails_result_enum: Option<String>,
    locals: Vec<LocalDecl>,
    blocks: Vec<BasicBlock>,
    current_bb: BlockId,
    /// Stack of lexical scopes: var_name -> LocalId
    scopes: Vec<HashMap<String, LocalId>>,
    /// Locals in each scope that own heap resources and need RAII Drop on exit
    scope_drops: Vec<Vec<LocalId>>,
    /// Explicit runtime drop-flag tree per droppable local
    local_drops: HashMap<LocalId, DropNode>,
    loop_stack: Vec<LoopTargets>,
    /// Active `try`/`catch` handlers for `?` error propagation.
    try_catch_stack: Vec<TryCatchTarget>,
    /// Active structured concurrency scopes: `(scope_drop_depth, scope_handle_local)`.
    scope_joins: Vec<(usize, LocalId)>,
    /// Lexical stack of active effect handlers from `provide` blocks or hidden parameters.
    active_handlers: Vec<HashMap<String, ActiveHandler>>,
    /// Pending specialized `needs` function requests discovered during lowering.
    pending_specs: Vec<EffectSpecRequest>,
    /// Current specialization recursion depth.
    effect_mono_depth: usize,
}

fn lower_fn(
    f: &FnDef,
    typed: &TypedProgram,
    layouts: &HashMap<String, StructLayout>,
) -> (MirFunction, Vec<EffectSpecRequest>) {
    lower_fn_specialized(f, &f.name, &[], 0, typed, layouts)
}

fn lower_fn_specialized(
    f: &FnDef,
    mir_name: &str,
    handler_tuple: &[(String, String)],
    effect_mono_depth: usize,
    typed: &TypedProgram,
    layouts: &HashMap<String, StructLayout>,
) -> (MirFunction, Vec<EffectSpecRequest>) {
    let sig = &typed.functions[&f.name];
    let fails_result_enum = match &sig.return_type {
        Type::Enum(en) if typed.fails_result_enums.contains_key(en) => Some(en.clone()),
        _ => None,
    };
    let mut b = MirBuilder {
        typed,
        layouts,
        return_type: sig.return_type.clone(),
        fails_result_enum,
        locals: Vec::new(),
        blocks: Vec::new(),
        current_bb: 0,
        scopes: vec![HashMap::new()],
        scope_drops: vec![Vec::new()],
        local_drops: HashMap::new(),
        loop_stack: Vec::new(),
        try_catch_stack: Vec::new(),
        scope_joins: Vec::new(),
        active_handlers: vec![HashMap::new()],
        pending_specs: Vec::new(),
        effect_mono_depth,
    };
    b.current_bb = b.new_block();

    let mut params = Vec::new();
    // Prepend hidden handler reference parameters in canonical effect order (omitting ZST handlers)
    for (eff_name, handler_type) in handler_tuple {
        if is_zst_handler(handler_type, typed) {
            b.active_handlers[0].insert(
                eff_name.clone(),
                ActiveHandler {
                    handler_type: handler_type.clone(),
                    local_id: None,
                    is_ref: false,
                    is_mutable_ref: false,
                },
            );
        } else {
            let needs_mut = handler_requires_mut(handler_type, eff_name, typed);
            let hty = Type::Ref {
                mutable: needs_mut,
                inner: Box::new(Type::Struct(handler_type.clone())),
            };
            let lid = b.alloc_local(format!("__eff_{}", eff_name), hty);
            params.push(lid);
            b.active_handlers[0].insert(
                eff_name.clone(),
                ActiveHandler {
                    handler_type: handler_type.clone(),
                    local_id: Some(lid),
                    is_ref: true,
                    is_mutable_ref: needs_mut,
                },
            );
        }
    }

    for (pname, _, pty) in &sig.params {
        let lid = b.alloc_local(pname.clone(), normalize_mir_type(pty));
        params.push(lid);
        b.scopes[0].insert(pname.clone(), lid);
        b.register_droppable_local(lid, pty, 0);
    }

    let tail_val = b.lower_block(&f.body);
    if !b.is_current_terminated() {
        if b.fails_result_enum.is_some() {
            let wrapped = b.wrap_return_value(tail_val);
            b.emit_drops_from_depth(0);
            b.terminate(Terminator::Return(wrapped));
        } else {
            b.emit_drops_from_depth(0);
            if let Some(val) = tail_val {
                b.terminate(Terminator::Return(Some(val)));
            } else if sig.return_type == Type::Unit {
                b.terminate(Terminator::Return(None));
            } else {
                b.terminate(Terminator::Unreachable);
            }
        }
    }

    (
        MirFunction {
            name: mir_name.to_string(),
            params,
            return_type: normalize_mir_type(&sig.return_type),
            multiversion: sig.multiversion.clone(),
            fast_math: sig.fast_math,
            locals: b.locals,
            blocks: b.blocks,
        },
        b.pending_specs,
    )
}

impl<'a> MirBuilder<'a> {
    fn lookup_active_handler(&self, eff_name: &str) -> Option<ActiveHandler> {
        for frame in self.active_handlers.iter().rev() {
            if let Some(h) = frame.get(eff_name) {
                return Some(h.clone());
            }
        }
        None
    }

    fn resolve_effectful_call(&mut self, callee: &str, args: Vec<Operand>) -> (String, Vec<Operand>) {
        let Some(needed_raw) = self.typed.fn_needs.get(callee) else {
            return (callee.to_string(), args);
        };
        if needed_raw.is_empty() {
            return (callee.to_string(), args);
        }

        // Compute transitive closure of required effects including `needs` declared on active handler methods.
        let mut queue: std::collections::VecDeque<String> = needed_raw.iter().cloned().collect();
        let mut visited: std::collections::HashSet<String> = needed_raw.iter().cloned().collect();
        while let Some(eff) = queue.pop_front() {
            let Some(active) = self.lookup_active_handler(&eff) else {
                return (callee.to_string(), args);
            };
            if let Some(impl_info) = self
                .typed
                .effect_impls
                .get(&(active.handler_type.clone(), eff.clone()))
            {
                for method_info in impl_info.methods.values() {
                    if let Some(method_needs) = self.typed.fn_needs.get(&method_info.mangled_name) {
                        for m_eff in method_needs {
                            if visited.insert(m_eff.clone()) {
                                queue.push_back(m_eff.clone());
                            }
                        }
                    }
                }
            }
        }

        let mut needed: Vec<String> = visited.into_iter().collect();
        needed.sort();

        let mut handler_tuple = Vec::with_capacity(needed.len());
        let mut hidden_args = Vec::new();
        for eff in &needed {
            let Some(active) = self.lookup_active_handler(eff) else {
                return (callee.to_string(), args);
            };
            let needs_mut = handler_requires_mut(&active.handler_type, eff, self.typed);
            handler_tuple.push((eff.clone(), active.handler_type.clone()));
            if let Some(lid) = active.local_id {
                if active.is_ref {
                    assert!(
                        !needs_mut || active.is_mutable_ref,
                        "MIR soundness invariant violated: immutable `&{}` handler forwarded for mutating effect `{}`",
                        active.handler_type,
                        eff
                    );
                    hidden_args.push(Operand::Copy(Place::Local(lid)));
                } else {
                    let ref_ty = Type::Ref {
                        mutable: needs_mut,
                        inner: Box::new(Type::Struct(active.handler_type.clone())),
                    };
                    let ref_tmp = self.alloc_temp(ref_ty);
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(ref_tmp),
                        Rvalue::Ref {
                            mutable: needs_mut,
                            place: Place::Local(lid),
                        },
                    ));
                    hidden_args.push(Operand::Copy(Place::Local(ref_tmp)));
                }
            }
        }

        let spec_name = mangle_effect_spec(callee, &handler_tuple);
        self.pending_specs.push(EffectSpecRequest {
            fn_name: callee.to_string(),
            handler_tuple,
            spec_name: spec_name.clone(),
            depth: self.effect_mono_depth + 1,
        });
        hidden_args.extend(args);
        (spec_name, hidden_args)
    }

    fn rewrite_specialized_async_frame_type(
        ty: Type,
        callee: &str,
        resolved_callee: &str,
    ) -> Type {
        if resolved_callee != callee {
            if let Type::Struct(ref s) = ty {
                if s.strip_prefix("__AsyncFrame_") == Some(callee) {
                    return Type::Struct(format!("__AsyncFrame_{}", resolved_callee));
                }
            }
        }
        ty
    }

    fn operand_local_type(&self, op: &Operand) -> Option<Type> {
        match op {
            Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => {
                self.locals.get(*lid).map(|l| l.ty.clone())
            }
            _ => None,
        }
    }

    fn alloc_local(&mut self, name: String, ty: Type) -> LocalId {
        let ty = normalize_mir_type(&ty);
        let id = self.locals.len();
        let alias = alias_meta_for_type(&ty, self.layouts);
        self.locals.push(LocalDecl {
            id,
            name,
            ty,
            alias,
        });
        id
    }

    fn alloc_temp(&mut self, ty: Type) -> LocalId {
        let ty = normalize_mir_type(&ty);
        let id = self.locals.len();
        let alias = alias_meta_for_type(&ty, self.layouts);
        self.locals.push(LocalDecl {
            id,
            name: format!("_t{}", id),
            ty,
            alias,
        });
        id
    }

    fn new_block(&mut self) -> BlockId {
        let id = self.blocks.len();
        self.blocks.push(BasicBlock {
            id,
            stmts: Vec::new(),
            terminator: Terminator::Unreachable,
            is_loop_header: false,
            loop_latch_target: None,
        });
        id
    }

    fn push_stmt(&mut self, stmt: MirStmt) {
        self.blocks[self.current_bb].stmts.push(stmt);
    }

    fn terminate(&mut self, term: Terminator) {
        self.blocks[self.current_bb].terminator = term;
    }

    fn is_current_terminated(&self) -> bool {
        !matches!(
            self.blocks[self.current_bb].terminator,
            Terminator::Unreachable
        )
    }

    fn lookup_var(&self, name: &str) -> Option<LocalId> {
        for scope in self.scopes.iter().rev() {
            if let Some(&lid) = scope.get(name) {
                return Some(lid);
            }
        }
        None
    }

    fn alloc_drop_flag(&mut self) -> LocalId {
        let id = self.locals.len();
        let alias = alias_meta_for_type(&Type::Bool, self.layouts);
        self.locals.push(LocalDecl {
            id,
            name: format!("_df{}", id),
            ty: Type::Bool,
            alias,
        });
        id
    }

    fn alloc_drop_node(&mut self, ty: &Type) -> Option<DropNode> {
        if !ty.needs_drop(&self.typed.structs) {
            return None;
        }
        match ty {
            Type::Box(inner) => {
                if let Some(inner_node) = self.alloc_drop_node(inner) {
                    let outer_flag = self.alloc_drop_flag();
                    Some(DropNode::Box {
                        outer_flag,
                        inner: Box::new(inner_node),
                    })
                } else {
                    let flag = self.alloc_drop_flag();
                    Some(DropNode::Leaf { flag })
                }
            }
            Type::Struct(name) if Type::is_lock_guard_struct(name) => {
                let flag = self.alloc_drop_flag();
                Some(DropNode::Leaf { flag })
            }
            Type::Struct(name) => {
                if Type::is_lock_guard_struct(name) {
                    let flag = self.alloc_drop_flag();
                    return Some(DropNode::Leaf { flag });
                }
                let info = self.typed.structs.get(name)?;
                let mut fields = Vec::new();
                for (fname, fty) in &info.fields {
                    if let Some(fnode) = self.alloc_drop_node(fty) {
                        fields.push((fname.clone(), fty.clone(), fnode));
                    }
                }
                if fields.is_empty() {
                    None
                } else {
                    Some(DropNode::Struct {
                        struct_name: name.clone(),
                        fields,
                    })
                }
            }
            Type::Array { elem, .. } if elem.needs_drop(&self.typed.structs) => {
                let flag = self.alloc_drop_flag();
                Some(DropNode::Leaf { flag })
            }
            _ => None,
        }
    }

    fn set_drop_node_flags(&mut self, node: &DropNode, val: bool) {
        match node {
            DropNode::Leaf { flag } => {
                self.push_stmt(MirStmt::Assign(
                    Place::Local(*flag),
                    Rvalue::Use(Operand::ConstBool(val)),
                ));
            }
            DropNode::Box { outer_flag, inner } => {
                self.push_stmt(MirStmt::Assign(
                    Place::Local(*outer_flag),
                    Rvalue::Use(Operand::ConstBool(val)),
                ));
                self.set_drop_node_flags(inner, val);
            }
            DropNode::Struct { fields, .. } => {
                for (_, _, fnode) in fields {
                    self.set_drop_node_flags(fnode, val);
                }
            }
        }
    }

    fn register_droppable_local(&mut self, lid: LocalId, ty: &Type, scope_idx: usize) {
        if let Some(node) = self.alloc_drop_node(ty) {
            self.set_drop_node_flags(&node, true);
            self.local_drops.insert(lid, node);
            if let Some(sd) = self.scope_drops.get_mut(scope_idx) {
                sd.push(lid);
            }
        }
    }

    fn extract_owned_place_path(&self, expr: &Expr) -> Option<(String, Vec<MirPlaceProj>)> {
        match &expr.kind {
            ExprKind::Ident(name) => Some((name.clone(), Vec::new())),
            ExprKind::Deref(inner) => {
                let inner_ty = self.typed.expr_types.get(&inner.key())?;
                if matches!(inner_ty, Type::Box(_)) {
                    let (root, mut path) = self.extract_owned_place_path(inner)?;
                    path.push(MirPlaceProj::Deref);
                    Some((root, path))
                } else {
                    None
                }
            }
            ExprKind::FieldAccess { base, field } => {
                let base_ty = self.typed.expr_types.get(&base.key())?;
                match base_ty {
                    Type::Struct(_) => {
                        let (root, mut path) = self.extract_owned_place_path(base)?;
                        path.push(MirPlaceProj::Field(field.clone()));
                        Some((root, path))
                    }
                    Type::Box(_) => {
                        let (root, mut path) = self.extract_owned_place_path(base)?;
                        path.push(MirPlaceProj::Deref);
                        path.push(MirPlaceProj::Field(field.clone()));
                        Some((root, path))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn find_drop_subnode<'b>(node: &'b DropNode, path: &[MirPlaceProj]) -> Option<&'b DropNode> {
        if path.is_empty() {
            return Some(node);
        }
        match (node, &path[0]) {
            (DropNode::Box { inner, .. }, MirPlaceProj::Deref) => {
                Self::find_drop_subnode(inner, &path[1..])
            }
            (DropNode::Struct { fields, .. }, MirPlaceProj::Field(fname)) => fields
                .iter()
                .find(|(f, _, _)| f == fname)
                .and_then(|(_, _, fnode)| Self::find_drop_subnode(fnode, &path[1..])),
            _ => None,
        }
    }

    fn clear_moved_place_flags(&mut self, expr: &Expr) {
        if let Some((root, path)) = self.extract_owned_place_path(expr) {
            if let Some(lid) = self.lookup_var(&root) {
                if let Some(subnode) = self
                    .local_drops
                    .get(&lid)
                    .and_then(|n| Self::find_drop_subnode(n, &path))
                    .cloned()
                {
                    self.set_drop_node_flags(&subnode, false);
                }
            }
        }
    }

    fn emit_drop_node(&mut self, place: Place, ty: &Type, node: &DropNode) {
        match node {
            DropNode::Leaf { flag } => {
                let drop_bb = self.new_block();
                let after_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: Operand::Copy(Place::Local(*flag)),
                    then_bb: drop_bb,
                    else_bb: after_bb,
                });
                self.current_bb = drop_bb;
                self.push_stmt(MirStmt::Assign(
                    Place::Local(*flag),
                    Rvalue::Use(Operand::ConstBool(false)),
                ));
                self.push_stmt(MirStmt::Drop {
                    place,
                    ty: ty.clone(),
                    shallow: false,
                });
                self.terminate(Terminator::Goto(after_bb));
                self.current_bb = after_bb;
            }
            DropNode::Struct {
                struct_name,
                fields,
            } => {
                for (fname, fty, fnode) in fields {
                    let field_place = match &place {
                        Place::Deref(ptr_lid) => Place::Field {
                            base: Box::new(Place::Local(*ptr_lid)),
                            struct_name: struct_name.clone(),
                            field: fname.clone(),
                            through_ptr: true,
                        },
                        _ => Place::Field {
                            base: Box::new(place.clone()),
                            struct_name: struct_name.clone(),
                            field: fname.clone(),
                            through_ptr: false,
                        },
                    };
                    self.emit_drop_node(field_place, fty, fnode);
                }
            }
            DropNode::Box { outer_flag, inner } => {
                let drop_bb = self.new_block();
                let after_bb = self.new_block();
                self.terminate(Terminator::Branch {
                    cond: Operand::Copy(Place::Local(*outer_flag)),
                    then_bb: drop_bb,
                    else_bb: after_bb,
                });
                self.current_bb = drop_bb;
                self.push_stmt(MirStmt::Assign(
                    Place::Local(*outer_flag),
                    Rvalue::Use(Operand::ConstBool(false)),
                ));
                let ptr_lid = match &place {
                    Place::Local(lid) => *lid,
                    _ => {
                        let tmp = self.alloc_temp(ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            Place::Local(tmp),
                            Rvalue::Use(Operand::Copy(place)),
                        ));
                        tmp
                    }
                };
                if let Type::Box(inner_ty) = ty {
                    self.emit_drop_node(Place::Deref(ptr_lid), inner_ty, inner);
                }
                self.push_stmt(MirStmt::Drop {
                    place: Place::Local(ptr_lid),
                    ty: ty.clone(),
                    shallow: true,
                });
                self.terminate(Terminator::Goto(after_bb));
                self.current_bb = after_bb;
            }
        }
    }

    fn emit_drop_for_local(&mut self, lid: LocalId) {
        if let Some(node) = self.local_drops.get(&lid).cloned() {
            let ty = self.locals[lid].ty.clone();
            self.emit_drop_node(Place::Local(lid), &ty, &node);
        }
    }

    fn emit_drops_for_top_scope(&mut self) {
        if let Some(drops) = self.scope_drops.last().cloned() {
            for lid in drops.into_iter().rev() {
                self.emit_drop_for_local(lid);
            }
        }
    }

    fn emit_drops_from_depth(&mut self, min_depth: usize) {
        // First join any active structured concurrency scopes at or deeper than `min_depth`
        // BEFORE dropping any local variables that child tasks may be borrowing.
        let active_joins: Vec<LocalId> = self
            .scope_joins
            .iter()
            .rev()
            .filter(|(d, _)| *d >= min_depth)
            .map(|(_, lid)| *lid)
            .collect();
        for scope_lid in active_joins {
            self.push_stmt(MirStmt::Call {
                dest: None,
                callee: "sync_scope_join".to_string(),
                args: vec![Operand::Copy(Place::Local(scope_lid))],
            });
        }

        let depth = self.scope_drops.len();
        for d in (min_depth..depth).rev() {
            let drops = self.scope_drops[d].clone();
            for lid in drops.into_iter().rev() {
                self.emit_drop_for_local(lid);
            }
        }
    }

    fn lower_block(&mut self, block: &Block) -> Option<Operand> {
        self.scopes.push(HashMap::new());
        self.scope_drops.push(Vec::new());

        for stmt in &block.stmts {
            if self.is_current_terminated() {
                break;
            }
            self.lower_stmt(stmt);
        }

        let tail = if !self.is_current_terminated() {
            block.tail_expr.as_ref().map(|e| self.lower_expr(e))
        } else {
            None
        };

        if !self.is_current_terminated() {
            self.emit_drops_for_top_scope();
        }
        self.scopes.pop();
        self.scope_drops.pop();
        tail
    }

    fn lower_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Error => {}
            StmtKind::Let { name, init, .. } => {
                let val = self.lower_expr(init);
                let ty = self.operand_local_type(&val).unwrap_or_else(|| {
                    self.typed
                        .expr_types
                        .get(&init.key())
                        .cloned()
                        .unwrap_or(Type::Unit)
                });
                let lid = self.alloc_local(name.clone(), ty.clone());
                self.push_stmt(MirStmt::Assign(Place::Local(lid), Rvalue::Use(val)));
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name.clone(), lid);
                }
                let scope_idx = self.scope_drops.len().saturating_sub(1);
                self.register_droppable_local(lid, &ty, scope_idx);
            }
            StmtKind::Assign { target, value } => {
                let val = self.lower_expr(value);
                let place = self.lower_place(target);
                let target_ty = self
                    .typed
                    .expr_types
                    .get(&target.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                // If reassigning a droppable owned place, drop its currently live parts first
                // (guarded by drop flags), then overwrite and re-initialize its drop flags.
                let owned_subnode = self.extract_owned_place_path(target).and_then(|(root, path)| {
                    let lid = self.lookup_var(&root)?;
                    self.local_drops
                        .get(&lid)
                        .and_then(|n| Self::find_drop_subnode(n, &path))
                        .cloned()
                });
                if let Some(ref subnode) = owned_subnode {
                    self.emit_drop_node(place.clone(), &target_ty, subnode);
                }
                self.push_stmt(MirStmt::Assign(place, Rvalue::Use(val)));
                if let Some(ref subnode) = owned_subnode {
                    self.set_drop_node_flags(subnode, true);
                }
            }
            StmtKind::Expr(e) => {
                let val = self.lower_expr(e);
                let ty = self
                    .typed
                    .expr_types
                    .get(&e.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                if ty.needs_drop(&self.typed.structs) {
                    if let Operand::Copy(Place::Local(tmp)) | Operand::Move(tmp) = val {
                        if !self.local_drops.contains_key(&tmp) {
                            self.push_stmt(MirStmt::Drop {
                                place: Place::Local(tmp),
                                ty,
                                shallow: false,
                            });
                        }
                    }
                }
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                let cond_op = self.lower_expr(cond);
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let join_bb = self.new_block();

                self.terminate(Terminator::Branch {
                    cond: cond_op,
                    then_bb,
                    else_bb,
                });

                self.current_bb = then_bb;
                self.lower_block(then_block);
                if !self.is_current_terminated() {
                    self.terminate(Terminator::Goto(join_bb));
                }

                self.current_bb = else_bb;
                if let Some(eb) = else_block {
                    self.lower_block(eb);
                }
                if !self.is_current_terminated() {
                    self.terminate(Terminator::Goto(join_bb));
                }

                self.current_bb = join_bb;
            }
            StmtKind::While { cond, body } => {
                let cond_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.blocks[cond_bb].is_loop_header = true;

                self.terminate(Terminator::Goto(cond_bb));

                self.current_bb = cond_bb;
                let cond_op = self.lower_expr(cond);
                self.terminate(Terminator::Branch {
                    cond: cond_op,
                    then_bb: body_bb,
                    else_bb: exit_bb,
                });

                self.loop_stack.push(LoopTargets {
                    continue_bb: cond_bb,
                    break_bb: exit_bb,
                    scope_depth: self.scope_drops.len(),
                });

                self.current_bb = body_bb;
                self.lower_block(body);
                if !self.is_current_terminated() {
                    self.blocks[self.current_bb].loop_latch_target = Some(cond_bb);
                    self.terminate(Terminator::Goto(cond_bb));
                }

                self.loop_stack.pop();
                self.current_bb = exit_bb;
            }
            StmtKind::Scope { body } => {
                let scope_local = self.alloc_temp(Type::U64);
                self.push_stmt(MirStmt::Call {
                    dest: Some(scope_local),
                    callee: "sync_scope_enter".to_string(),
                    args: Vec::new(),
                });
                let depth = self.scope_drops.len();
                self.scope_joins.push((depth, scope_local));
                self.lower_block(body);
                self.scope_joins.pop();
                if !self.is_current_terminated() {
                    self.push_stmt(MirStmt::Call {
                        dest: None,
                        callee: "sync_scope_join".to_string(),
                        args: vec![Operand::Copy(Place::Local(scope_local))],
                    });
                }
            }
            StmtKind::Return(opt_expr) => {
                let val = opt_expr.as_ref().map(|e| self.lower_expr(e));
                let ret_val = self.wrap_return_value(val);
                self.emit_drops_from_depth(0);
                self.terminate(Terminator::Return(ret_val));
            }
            StmtKind::Break => {
                if let Some(lt) = self.loop_stack.last() {
                    let break_bb = lt.break_bb;
                    let depth = lt.scope_depth;
                    self.emit_drops_from_depth(depth);
                    self.terminate(Terminator::Goto(break_bb));
                }
            }
            StmtKind::Continue => {
                if let Some(lt) = self.loop_stack.last() {
                    let cont_bb = lt.continue_bb;
                    let depth = lt.scope_depth;
                    self.emit_drops_from_depth(depth);
                    self.terminate(Terminator::Goto(cont_bb));
                }
            }
            StmtKind::BreakVal(opt_expr) => {
                if let Some(e) = opt_expr {
                    self.lower_expr(e);
                }
                if let Some(lt) = self.loop_stack.last() {
                    let break_bb = lt.break_bb;
                    let depth = lt.scope_depth;
                    self.emit_drops_from_depth(depth);
                    self.terminate(Terminator::Goto(break_bb));
                }
            }
            StmtKind::LetPat { pat, init, .. } => {
                let ty = self
                    .typed
                    .expr_types
                    .get(&init.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let val = self.lower_expr(init);
                if let PatternKind::Binding { name, .. } = &pat.kind {
                    let lid = self.alloc_local(name.clone(), ty.clone());
                    self.push_stmt(MirStmt::Assign(Place::Local(lid), Rvalue::Use(val)));
                    if let Some(scope) = self.scopes.last_mut() {
                        scope.insert(name.clone(), lid);
                    }
                    let scope_idx = self.scope_drops.len().saturating_sub(1);
                    self.register_droppable_local(lid, &ty, scope_idx);
                }
            }
            StmtKind::For { pat, iter, body } => {
                if let ExprKind::Range {
                    start,
                    end,
                    inclusive,
                } = &iter.kind
                {
                    let start_op = self.lower_expr(start);
                    let end_op = self.lower_expr(end);
                    let idx_ty = self
                        .typed
                        .expr_types
                        .get(&start.key())
                        .cloned()
                        .unwrap_or(Type::I64);
                    let idx_lid = self.alloc_temp(idx_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(idx_lid),
                        Rvalue::Use(start_op),
                    ));
                    let end_lid = self.alloc_temp(idx_ty.clone());
                    self.push_stmt(MirStmt::Assign(Place::Local(end_lid), Rvalue::Use(end_op)));

                    self.scopes.push(HashMap::new());
                    if let ichor_ast::PatternKind::Binding { name, .. } = &pat.kind {
                        if let Some(scope) = self.scopes.last_mut() {
                            scope.insert(name.clone(), idx_lid);
                        }
                    }

                    let cond_bb = self.new_block();
                    let body_bb = self.new_block();
                    let step_bb = self.new_block();
                    let exit_bb = self.new_block();
                    self.blocks[cond_bb].is_loop_header = true;
                    self.terminate(Terminator::Goto(cond_bb));

                    self.current_bb = cond_bb;
                    let cmp_op = if *inclusive {
                        BinaryOp::Le
                    } else {
                        BinaryOp::Lt
                    };
                    let cond_lid = self.alloc_temp(Type::Bool);
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(cond_lid),
                        Rvalue::Binary(
                            cmp_op,
                            Operand::Copy(Place::Local(idx_lid)),
                            Operand::Copy(Place::Local(end_lid)),
                        ),
                    ));
                    self.terminate(Terminator::Branch {
                        cond: Operand::Copy(Place::Local(cond_lid)),
                        then_bb: body_bb,
                        else_bb: exit_bb,
                    });

                    self.loop_stack.push(LoopTargets {
                        continue_bb: step_bb,
                        break_bb: exit_bb,
                        scope_depth: self.scope_drops.len(),
                    });
                    self.current_bb = body_bb;
                    self.lower_block(body);
                    if !self.is_current_terminated() {
                        self.terminate(Terminator::Goto(step_bb));
                    }
                    self.loop_stack.pop();

                    self.current_bb = step_bb;
                    let next_lid = self.alloc_temp(idx_ty.clone());
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(next_lid),
                        Rvalue::Binary(
                            BinaryOp::Add,
                            Operand::Copy(Place::Local(idx_lid)),
                            Operand::ConstInt(1, idx_ty),
                        ),
                    ));
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(idx_lid),
                        Rvalue::Use(Operand::Copy(Place::Local(next_lid))),
                    ));
                    self.blocks[step_bb].loop_latch_target = Some(cond_bb);
                    self.terminate(Terminator::Goto(cond_bb));

                    self.scopes.pop();
                    self.current_bb = exit_bb;
                } else {
                    self.lower_expr(iter);
                    let cond_bb = self.new_block();
                    let body_bb = self.new_block();
                    let exit_bb = self.new_block();
                    self.blocks[cond_bb].is_loop_header = true;
                    self.terminate(Terminator::Goto(cond_bb));

                    self.current_bb = cond_bb;
                    self.terminate(Terminator::Branch {
                        cond: Operand::ConstBool(false),
                        then_bb: body_bb,
                        else_bb: exit_bb,
                    });

                    self.loop_stack.push(LoopTargets {
                        continue_bb: cond_bb,
                        break_bb: exit_bb,
                        scope_depth: self.scope_drops.len(),
                    });
                    self.current_bb = body_bb;
                    self.lower_block(body);
                    if !self.is_current_terminated() {
                        self.blocks[self.current_bb].loop_latch_target = Some(cond_bb);
                        self.terminate(Terminator::Goto(cond_bb));
                    }
                    self.loop_stack.pop();
                    self.current_bb = exit_bb;
                }
            }
            StmtKind::Loop { body, .. } => {
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.blocks[body_bb].is_loop_header = true;
                self.terminate(Terminator::Goto(body_bb));

                self.loop_stack.push(LoopTargets {
                    continue_bb: body_bb,
                    break_bb: exit_bb,
                    scope_depth: self.scope_drops.len(),
                });
                self.current_bb = body_bb;
                self.lower_block(body);
                if !self.is_current_terminated() {
                    self.blocks[self.current_bb].loop_latch_target = Some(body_bb);
                    self.terminate(Terminator::Goto(body_bb));
                }
                self.loop_stack.pop();
                self.current_bb = exit_bb;
            }
        }
    }

    fn lower_place(&mut self, expr: &Expr) -> Place {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if let Some(lid) = self.lookup_var(name) {
                    Place::Local(lid)
                } else {
                    Place::Static(name.clone())
                }
            }
            ExprKind::Deref(inner) => {
                let op = self.lower_expr_no_move(inner);
                match op {
                    Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => Place::Deref(lid),
                    other => {
                        let ty = self
                            .typed
                            .expr_types
                            .get(&inner.key())
                            .cloned()
                            .unwrap_or(Type::I64);
                        let tmp = self.alloc_temp(ty);
                        self.push_stmt(MirStmt::Assign(Place::Local(tmp), Rvalue::Use(other)));
                        Place::Deref(tmp)
                    }
                }
            }
            ExprKind::FieldAccess { base, field } => {
                let base_ty = self
                    .typed
                    .expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let (struct_name, through_ptr) = match &base_ty {
                    Type::Struct(n) => (n.clone(), false),
                    Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                        match inner.as_ref() {
                            Type::Struct(n) => (n.clone(), true),
                            _ => (String::new(), true),
                        }
                    }
                    _ => (String::new(), false),
                };
                let base_place = self.lower_place(base);
                Place::Field {
                    base: Box::new(base_place),
                    struct_name,
                    field: field.clone(),
                    through_ptr,
                }
            }
            ExprKind::Index { base, index } => {
                let base_ty = self
                    .typed
                    .expr_types
                    .get(&base.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let through_ptr =
                    matches!(base_ty, Type::Ref { .. } | Type::RawPtr { .. } | Type::Box(_));
                let array_len = match &base_ty {
                    Type::Array { len, .. } => Some(*len),
                    Type::Ref { inner, .. } | Type::RawPtr { inner, .. } | Type::Box(inner) => {
                        match inner.as_ref() {
                            Type::Array { len, .. } => Some(*len),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                let base_place = self.lower_place(base);
                let idx_op = self.lower_expr(index);
                if let Some(len) = array_len {
                    if !matches!(base_ty, Type::RawPtr { .. }) {
                        self.push_stmt(MirStmt::BoundsCheck {
                            index: idx_op.clone(),
                            len,
                        });
                    }
                }
                Place::Index {
                    base: Box::new(base_place),
                    index: Box::new(idx_op),
                    through_ptr,
                    array_len,
                }
            }
            _ => {
                let ty = self
                    .typed
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::I64);
                let val = self.lower_expr(expr);
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(Place::Local(tmp), Rvalue::Use(val)));
                Place::Local(tmp)
            }
        }
    }

    fn lower_expr_no_move(&mut self, expr: &Expr) -> Operand {
        match &expr.kind {
            ExprKind::Ident(name) => {
                if let Some(lid) = self.lookup_var(name) {
                    return Operand::Copy(Place::Local(lid));
                }
                Operand::Copy(Place::Static(name.clone()))
            }
            ExprKind::FieldAccess { .. } | ExprKind::Deref(_) | ExprKind::Index { .. } => {
                let ty = self
                    .typed
                    .expr_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::I64);
                let place = self.lower_place(expr);
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Use(Operand::Copy(place)),
                ));
                Operand::Copy(Place::Local(tmp))
            }
            _ => self.lower_expr(expr),
        }
    }

    fn lower_expr(&mut self, expr: &Expr) -> Operand {
        let ty = self
            .typed
            .expr_types
            .get(&expr.key())
            .cloned()
            .unwrap_or(Type::Unit);

        match &expr.kind {
            ExprKind::IntLit(v) => Operand::ConstInt(*v, ty),
            ExprKind::FloatLit(v) => Operand::ConstFloat(*v, ty),
            ExprKind::BoolLit(b) => Operand::ConstBool(*b),
            ExprKind::StringLit(s) => {
                if matches!(ty, Type::RawPtr { .. }) {
                    Operand::ConstCStr(s.clone())
                } else {
                    Operand::ConstStr(s.clone())
                }
            }
            ExprKind::UnitLit | ExprKind::Error => Operand::Unit,
            ExprKind::Ident(name) => {
                if let Some(lid) = self.lookup_var(name) {
                    if self.locals[lid].ty.is_copy() {
                        Operand::Copy(Place::Local(lid))
                    } else {
                        // Ownership transfers out; clear drop flags so original owner does not drop it
                        if let Some(node) = self.local_drops.get(&lid).cloned() {
                            self.set_drop_node_flags(&node, false);
                        }
                        Operand::Move(lid)
                    }
                } else if name == "None" {
                    if let Type::Enum(en) = &ty {
                        return self.build_enum_value(en, "None", Vec::new());
                    }
                    Operand::Unit
                } else if self.typed.functions.contains_key(name) {
                    Operand::FnAddr(name.clone())
                } else {
                    Operand::Copy(Place::Static(name.clone()))
                }
            }
            ExprKind::Unary { op, expr: inner } => {
                let val = self.lower_expr(inner);
                let mir_op = match op {
                    UnaryOp::Not
                        if ty.is_integer()
                            || matches!(&ty, Type::Simd { elem, .. } if elem.is_integer()) =>
                    {
                        UnaryOp::BitNot
                    }
                    other => *other,
                };
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Unary(mir_op, val),
                ));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::And | BinaryOp::Or => {
                    let l = self.lower_expr(lhs);
                    let res = self.alloc_temp(Type::Bool);
                    let rhs_bb = self.new_block();
                    let short_bb = self.new_block();
                    let join_bb = self.new_block();

                    let (then_bb, else_bb, short_val) = match op {
                        BinaryOp::And => (rhs_bb, short_bb, false),
                        BinaryOp::Or => (short_bb, rhs_bb, true),
                        _ => unreachable!(),
                    };

                    if !self.is_current_terminated() {
                        self.terminate(Terminator::Branch {
                            cond: l,
                            then_bb,
                            else_bb,
                        });
                    }

                    self.current_bb = short_bb;
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(res),
                        Rvalue::Use(Operand::ConstBool(short_val)),
                    ));
                    self.terminate(Terminator::Goto(join_bb));

                    self.current_bb = rhs_bb;
                    self.scopes.push(HashMap::new());
                    self.scope_drops.push(Vec::new());
                    let r = self.lower_expr(rhs);
                    if !self.is_current_terminated() {
                        self.push_stmt(MirStmt::Assign(Place::Local(res), Rvalue::Use(r)));
                        self.emit_drops_for_top_scope();
                        self.terminate(Terminator::Goto(join_bb));
                    }
                    self.scopes.pop();
                    self.scope_drops.pop();

                    self.current_bb = join_bb;
                    Operand::Copy(Place::Local(res))
                }
                _ => {
                    let l = self.lower_expr(lhs);
                    let r = self.lower_expr(rhs);
                    let tmp = self.alloc_temp(ty);
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(tmp),
                        Rvalue::Binary(*op, l, r),
                    ));
                    Operand::Copy(Place::Local(tmp))
                }
            },
            ExprKind::Borrow { mutable, expr: inner } => {
                let place = self.lower_place(inner);
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Ref {
                        mutable: *mutable,
                        place,
                    },
                ));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::Deref(inner) => {
                let place = self.lower_place(expr);
                let _ = inner;
                let is_copy = ty.is_copy();
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Use(Operand::Copy(place)),
                ));
                if !is_copy {
                    self.clear_moved_place_flags(expr);
                    Operand::Move(tmp)
                } else {
                    Operand::Copy(Place::Local(tmp))
                }
            }
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                if callee == "size_of" || callee == "align_of" {
                    let target_ty = if let Some(ta) = type_args.first() {
                        resolve_type_expr_for_mir(ta)
                    } else {
                        let type_name = match args.first().map(|a| &a.kind) {
                            Some(ExprKind::Ident(n)) => n.as_str(),
                            _ => "",
                        };
                        resolve_named_type_for_mir(type_name)
                    };
                    let tl = layout_of(&target_ty, self.layouts);
                    let val = if callee == "size_of" { tl.size } else { tl.align };
                    return Operand::ConstInt(val as i64, Type::I64);
                }
                if callee == "offset_of" {
                    let struct_name = match &args[0].kind {
                        ExprKind::Ident(n) => n.as_str(),
                        _ => "",
                    };
                    let field_name = match &args[1].kind {
                        ExprKind::Ident(n) => n.as_str(),
                        _ => "",
                    };
                    let off = self
                        .layouts
                        .get(struct_name)
                        .and_then(|sl| sl.fields.iter().find(|f| f.name == field_name))
                        .map(|f| f.offset)
                        .unwrap_or(0);
                    return Operand::ConstInt(off as i64, Type::I64);
                }
                if callee == "yield_now" {
                    return Operand::Unit;
                }
                if callee == "async_frame_size" {
                    let fn_name = match &args[0].kind {
                        ExprKind::Ident(n) => n.as_str(),
                        _ => "",
                    };
                    let tmp = self.alloc_temp(Type::I64);
                    self.push_stmt(MirStmt::Call {
                        dest: Some(tmp),
                        callee: format!("{}{}", async_lower::ASYNC_FRAME_SIZE_PREFIX, fn_name),
                        args: Vec::new(),
                    });
                    return Operand::Copy(Place::Local(tmp));
                }
                if callee == "fn_addr" {
                    let fn_name = match &args[0].kind {
                        ExprKind::Ident(n) => n.as_str(),
                        _ => "",
                    };
                    let tmp = self.alloc_temp(Type::U64);
                    self.push_stmt(MirStmt::Call {
                        dest: Some(tmp),
                        callee: format!("__ichor_fn_addr_{}", fn_name),
                        args: Vec::new(),
                    });
                    return Operand::Copy(Place::Local(tmp));
                }
                if callee == "block_on" {
                    let fut_op = self.lower_expr(&args[0]);
                    let fut_ty = self.operand_local_type(&fut_op).unwrap_or_else(|| {
                        self.typed
                            .expr_types
                            .get(&args[0].key())
                            .cloned()
                            .unwrap_or(Type::Unit)
                    });
                    if let Type::Struct(frame_name) = &fut_ty {
                        let poll_target = if let Some(sub_fn) = frame_name.strip_prefix("__AsyncFrame_") {
                            Some(sub_fn.to_string())
                        } else if self
                            .typed
                            .functions
                            .contains_key(&format!("__poll_{}", frame_name))
                        {
                            Some(frame_name.clone())
                        } else {
                            None
                        };
                        if let Some(sub_fn) = poll_target {
                            let frame_local = self.alloc_temp(fut_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(frame_local),
                                Rvalue::Use(fut_op),
                            ));
                            let frame_ref = self.alloc_temp(Type::Ref {
                                mutable: true,
                                inner: Box::new(fut_ty.clone()),
                            });
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(frame_ref),
                                Rvalue::Ref {
                                    mutable: true,
                                    place: Place::Local(frame_local),
                                },
                            ));
                            let frame_ptr = self.alloc_temp(Type::U64);
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(frame_ptr),
                                Rvalue::Cast(Operand::Copy(Place::Local(frame_ref)), Type::U64),
                            ));
                            let poll_addr = self.alloc_temp(Type::U64);
                            self.push_stmt(MirStmt::Call {
                                dest: Some(poll_addr),
                                callee: format!("__ichor_fn_addr___poll_{}", sub_fn),
                                args: Vec::new(),
                            });
                            let status_tmp = self.alloc_temp(Type::I64);
                            self.push_stmt(MirStmt::Call {
                                dest: Some(status_tmp),
                                callee: "task_rt_block_on_poll".to_string(),
                                args: vec![
                                    Operand::Copy(Place::Local(poll_addr)),
                                    Operand::Copy(Place::Local(frame_ptr)),
                                ],
                            });
                            if ty == Type::Unit {
                                return Operand::Unit;
                            }
                            let out_tmp = self.alloc_temp(ty);
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(out_tmp),
                                Rvalue::Use(Operand::Copy(Place::Field {
                                    base: Box::new(Place::Local(frame_local)),
                                    struct_name: frame_name.clone(),
                                    field: "__result".to_string(),
                                    through_ptr: false,
                                })),
                            ));
                            return Operand::Copy(Place::Local(out_tmp));
                        }
                    }
                    return Operand::Unit;
                }
                if callee == "spawn_scoped" {
                    if let (Some(fn_arg), Some(val_arg)) = (args.first(), args.get(1)) {
                        if let ExprKind::Ident(worker_name) = &fn_arg.kind {
                            let arg_op = self.lower_expr(val_arg);
                            if let Some(&(_, scope_local)) = self.scope_joins.last() {
                                let is_async_worker = self
                                    .typed
                                    .functions
                                    .get(worker_name)
                                    .is_some_and(|s| s.is_async);
                                if is_async_worker {
                                    let (resolved_callee, resolved_args) =
                                        self.resolve_effectful_call(worker_name, vec![arg_op]);
                                    let frame_ty = Type::Struct(format!(
                                        "__AsyncFrame_{}",
                                        resolved_callee
                                    ));
                                    let frame_tmp = self.alloc_temp(frame_ty);
                                    self.push_stmt(MirStmt::Call {
                                        dest: Some(frame_tmp),
                                        callee: resolved_callee.clone(),
                                        args: resolved_args,
                                    });
                                    self.push_stmt(MirStmt::Call {
                                        dest: None,
                                        callee: format!(
                                            "sync_scope_spawn_async::{}",
                                            resolved_callee
                                        ),
                                        args: vec![
                                            Operand::Copy(Place::Local(scope_local)),
                                            Operand::Move(frame_tmp),
                                        ],
                                    });
                                } else {
                                    let (resolved_worker, resolved_args) =
                                        self.resolve_effectful_call(worker_name, vec![arg_op]);
                                    let mut spawn_args = Vec::with_capacity(1 + resolved_args.len());
                                    spawn_args.push(Operand::Copy(Place::Local(scope_local)));
                                    spawn_args.extend(resolved_args);
                                    self.push_stmt(MirStmt::Call {
                                        dest: None,
                                        callee: format!("sync_scope_spawn_typed::{}", resolved_worker),
                                        args: spawn_args,
                                    });
                                }
                            }
                        }
                    }
                    return Operand::Unit;
                }
                if callee == "spawn_detached" {
                    if let (Some(fn_arg), Some(val_arg)) = (args.first(), args.get(1)) {
                        if let ExprKind::Ident(worker_name) = &fn_arg.kind {
                            let arg_op = self.lower_expr(val_arg);
                            let is_async_worker = self
                                .typed
                                .functions
                                .get(worker_name)
                                .is_some_and(|s| s.is_async);
                            if is_async_worker {
                                let frame_ty =
                                    Type::Struct(format!("__AsyncFrame_{}", worker_name));
                                let frame_tmp = self.alloc_temp(frame_ty);
                                self.push_stmt(MirStmt::Call {
                                    dest: Some(frame_tmp),
                                    callee: worker_name.clone(),
                                    args: vec![arg_op],
                                });
                                self.push_stmt(MirStmt::Call {
                                    dest: None,
                                    callee: format!("sync_detached_spawn_async::{}", worker_name),
                                    args: vec![Operand::Move(frame_tmp)],
                                });
                            } else {
                                self.push_stmt(MirStmt::Call {
                                    dest: None,
                                    callee: format!("sync_detached_spawn_typed::{}", worker_name),
                                    args: vec![arg_op],
                                });
                            }
                        }
                    }
                    return Operand::Unit;
                }
                if callee == "chan_send" {
                    if let (Some(ch_arg), Some(val_arg)) = (args.first(), args.get(1)) {
                        let ch_ty = self
                            .typed
                            .expr_types
                            .get(&ch_arg.key())
                            .cloned()
                            .unwrap_or(Type::U64);
                        let ch_op = self.lower_expr(ch_arg);
                        let ch_handle_op = match &ch_ty {
                            Type::Ref { inner, .. }
                                if matches!(inner.as_ref(), Type::Struct(n) if n == "Channel") =>
                            {
                                let ch_lid = match ch_op {
                                    Operand::Copy(Place::Local(l)) | Operand::Move(l) => l,
                                    other => {
                                        let t = self.alloc_temp(ch_ty.clone());
                                        self.push_stmt(MirStmt::Assign(
                                            Place::Local(t),
                                            Rvalue::Use(other),
                                        ));
                                        t
                                    }
                                };
                                let h_tmp = self.alloc_temp(Type::U64);
                                self.push_stmt(MirStmt::Assign(
                                    Place::Local(h_tmp),
                                    Rvalue::Use(Operand::Copy(Place::Field {
                                        base: Box::new(Place::Local(ch_lid)),
                                        struct_name: "Channel".to_string(),
                                        field: "handle".to_string(),
                                        through_ptr: true,
                                    })),
                                ));
                                Operand::Copy(Place::Local(h_tmp))
                            }
                            Type::Struct(n) if n == "Channel" => {
                                let ch_lid = match ch_op {
                                    Operand::Copy(Place::Local(l)) | Operand::Move(l) => l,
                                    other => {
                                        let t = self.alloc_temp(ch_ty.clone());
                                        self.push_stmt(MirStmt::Assign(
                                            Place::Local(t),
                                            Rvalue::Use(other),
                                        ));
                                        t
                                    }
                                };
                                let h_tmp = self.alloc_temp(Type::U64);
                                self.push_stmt(MirStmt::Assign(
                                    Place::Local(h_tmp),
                                    Rvalue::Use(Operand::Copy(Place::Field {
                                        base: Box::new(Place::Local(ch_lid)),
                                        struct_name: "Channel".to_string(),
                                        field: "handle".to_string(),
                                        through_ptr: false,
                                    })),
                                ));
                                Operand::Copy(Place::Local(h_tmp))
                            }
                            _ => ch_op,
                        };
                        let val_ty = self
                            .typed
                            .expr_types
                            .get(&val_arg.key())
                            .cloned()
                            .unwrap_or(Type::I64);
                        let val_op = self.lower_expr(val_arg);
                        let tmp = self.alloc_temp(Type::I64);
                        if val_ty == Type::I64 {
                            self.push_stmt(MirStmt::Call {
                                dest: Some(tmp),
                                callee: "sync_chan_send".to_string(),
                                args: vec![ch_handle_op, val_op],
                            });
                        } else {
                            self.push_stmt(MirStmt::Call {
                                dest: Some(tmp),
                                callee: "sync_chan_send_boxed".to_string(),
                                args: vec![ch_handle_op, val_op],
                            });
                        }
                        return Operand::Copy(Place::Local(tmp));
                    }
                    return Operand::ConstInt(0, Type::I64);
                }
                if callee == "box_new" {
                    let arg_op = self.lower_expr(&args[0]);
                    let inner_ty = match &ty {
                        Type::Box(inner) => (**inner).clone(),
                        _ => Type::I64,
                    };
                    let tmp = self.alloc_temp(ty);
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(tmp),
                        Rvalue::BoxNew {
                            value: arg_op,
                            inner_ty,
                        },
                    ));
                    return Operand::Move(tmp);
                }
                if ichor_typeck::is_simd_builtin(callee)
                    || matches!(
                        callee.as_str(),
                        "cpu_has_avx2"
                            | "cpu_has_fma"
                            | "cpu_has_sse4_2"
                            | "cpu_has_bmi1"
                            | "cpu_has_bmi2"
                    )
                {
                    return self.lower_simd_call(callee, args, ty);
                }
                let param_tys: Vec<Type> = self
                    .typed
                    .functions
                    .get(callee)
                    .map(|sig| sig.params.iter().map(|(_, _, t)| t.clone()).collect())
                    .unwrap_or_default();
                let lowered_args: Vec<Operand> = args
                    .iter()
                    .enumerate()
                    .map(|(idx, a)| {
                        let op = self.lower_expr(a);
                        let arg_ty = self.typed.expr_types.get(&a.key());
                        if matches!(arg_ty, Some(Type::Str))
                            && matches!(
                                param_tys.get(idx),
                                Some(Type::RawPtr { mutable: false, inner }) if **inner == Type::U8
                            )
                        {
                            let ptr_ty = Type::RawPtr {
                                mutable: false,
                                inner: Box::new(Type::U8),
                            };
                            let tmp = self.alloc_temp(ptr_ty.clone());
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(tmp),
                                Rvalue::Cast(op, ptr_ty),
                            ));
                            Operand::Copy(Place::Local(tmp))
                        } else {
                            op
                        }
                    })
                    .collect();
                if let Some(fn_local) = self.lookup_var(callee) {
                    let local_ty = self.locals[fn_local].ty.clone();
                    if matches!(local_ty, Type::FnPtr { .. }) {
                        if ty == Type::Unit {
                            self.push_stmt(MirStmt::CallIndirect {
                                dest: None,
                                callee: Operand::Copy(Place::Local(fn_local)),
                                args: lowered_args,
                            });
                            return Operand::Unit;
                        } else {
                            let is_copy = ty.is_copy();
                            let tmp = self.alloc_temp(ty);
                            self.push_stmt(MirStmt::CallIndirect {
                                dest: Some(tmp),
                                callee: Operand::Copy(Place::Local(fn_local)),
                                args: lowered_args,
                            });
                            return if is_copy {
                                Operand::Copy(Place::Local(tmp))
                            } else {
                                Operand::Move(tmp)
                            };
                        }
                    } else if let Type::Struct(ref env_name) = local_ty {
                        if env_name.starts_with("__closure_env_") {
                            let env_ref = self.alloc_temp(Type::Ref {
                                mutable: false,
                                inner: Box::new(local_ty.clone()),
                            });
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(env_ref),
                                Rvalue::Ref {
                                    mutable: false,
                                    place: Place::Local(fn_local),
                                },
                            ));
                            let mut call_args = vec![Operand::Copy(Place::Local(env_ref))];
                            call_args.extend(lowered_args);
                            let call_fn = format!("{}__call", env_name);
                            if ty == Type::Unit {
                                self.push_stmt(MirStmt::Call {
                                    dest: None,
                                    callee: call_fn,
                                    args: call_args,
                                });
                                return Operand::Unit;
                            } else {
                                let is_copy = ty.is_copy();
                                let tmp = self.alloc_temp(ty);
                                self.push_stmt(MirStmt::Call {
                                    dest: Some(tmp),
                                    callee: call_fn,
                                    args: call_args,
                                });
                                return if is_copy {
                                    Operand::Copy(Place::Local(tmp))
                                } else {
                                    Operand::Move(tmp)
                                };
                            }
                        }
                    }
                }
                let (resolved_callee, resolved_args) =
                    self.resolve_effectful_call(callee, lowered_args);
                let call_ty =
                    Self::rewrite_specialized_async_frame_type(ty, callee, &resolved_callee);
                if call_ty == Type::Unit {
                    self.push_stmt(MirStmt::Call {
                        dest: None,
                        callee: resolved_callee,
                        args: resolved_args,
                    });
                    Operand::Unit
                } else {
                    let is_copy = call_ty.is_copy();
                    let tmp = self.alloc_temp(call_ty);
                    self.push_stmt(MirStmt::Call {
                        dest: Some(tmp),
                        callee: resolved_callee,
                        args: resolved_args,
                    });
                    if is_copy {
                        Operand::Copy(Place::Local(tmp))
                    } else {
                        Operand::Move(tmp)
                    }
                }
            }
            ExprKind::SimdAssociatedCall { method, args, .. } => {
                let callee = match method.as_str() {
                    "splat" => "simd_splat",
                    "from_array" => "simd_from_array",
                    "load" => "simd_load",
                    "load_masked" => "simd_load_masked",
                    other => other,
                };
                self.lower_simd_call(callee, args, ty)
            }
            ExprKind::StructLit { name, fields, .. } => {
                if let Some((enum_name, var_name)) = name.split_once("::") {
                    if let Some(vinfo) = self
                        .typed
                        .enums
                        .get(enum_name)
                        .and_then(|en| en.variants.iter().find(|v| v.name == var_name && v.is_struct))
                    {
                        let field_order: Vec<String> =
                            vinfo.fields.iter().map(|(n, _)| n.clone()).collect();
                        let mut lowered_map: HashMap<String, Operand> = fields
                            .iter()
                            .map(|(k, v)| (k.clone(), self.lower_expr(v)))
                            .collect();
                        let payload_ops: Vec<Operand> = field_order
                            .iter()
                            .map(|fname| lowered_map.remove(fname).unwrap_or(Operand::Unit))
                            .collect();
                        return self.build_enum_value(enum_name, var_name, payload_ops);
                    }
                }
                let lowered_fields: Vec<(String, Operand)> = fields
                    .iter()
                    .map(|(k, v)| (k.clone(), self.lower_expr(v)))
                    .collect();
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::StructInit {
                        name: name.clone(),
                        fields: lowered_fields,
                    },
                ));
                Operand::Move(tmp)
            }
            ExprKind::FieldAccess { .. } | ExprKind::Index { .. } => {
                let place = self.lower_place(expr);
                let is_copy = ty.is_copy();
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Use(Operand::Copy(place)),
                ));
                if !is_copy && matches!(expr.kind, ExprKind::FieldAccess { .. }) {
                    self.clear_moved_place_flags(expr);
                    Operand::Move(tmp)
                } else {
                    Operand::Copy(Place::Local(tmp))
                }
            }
            ExprKind::ArrayLit(elems) => {
                let elem_ty = match &ty {
                    Type::Array { elem, .. } => (**elem).clone(),
                    _ => Type::I64,
                };
                let lowered: Vec<Operand> = elems.iter().map(|e| self.lower_expr(e)).collect();
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::ArrayInit {
                        elems: lowered,
                        elem_ty,
                    },
                ));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::ArrayRepeat { value, len } => {
                let elem_ty = match &ty {
                    Type::Array { elem, .. } => (**elem).clone(),
                    _ => Type::I64,
                };
                let val = self.lower_expr(value);
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::ArrayRepeat {
                        value: val,
                        len: *len,
                        elem_ty,
                    },
                ));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::Cast { expr: inner, .. } => {
                let val = self.lower_expr(inner);
                let tmp = self.alloc_temp(ty.clone());
                self.push_stmt(MirStmt::Assign(Place::Local(tmp), Rvalue::Cast(val, ty)));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::UnsafeBlock(block) | ExprKind::BlockExpr(block) => {
                self.lower_block(block).unwrap_or(Operand::Unit)
            }
            ExprKind::IfExpr {
                cond,
                then_block,
                else_branch,
            } => {
                let cond_op = self.lower_expr(cond);
                let then_bb = self.new_block();
                let else_bb = self.new_block();
                let join_bb = self.new_block();
                let res_local = if ty != Type::Unit {
                    Some(self.alloc_temp(ty.clone()))
                } else {
                    None
                };

                self.terminate(Terminator::Branch {
                    cond: cond_op,
                    then_bb,
                    else_bb,
                });

                self.current_bb = then_bb;
                let then_val = self.lower_block(then_block);
                if !self.is_current_terminated() {
                    if let (Some(rl), Some(tv)) = (res_local, then_val) {
                        self.push_stmt(MirStmt::Assign(Place::Local(rl), Rvalue::Use(tv)));
                    }
                    self.terminate(Terminator::Goto(join_bb));
                }

                self.current_bb = else_bb;
                if let Some(eb) = else_branch {
                    let else_val = self.lower_expr(eb);
                    if !self.is_current_terminated() {
                        if let Some(rl) = res_local {
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(rl),
                                Rvalue::Use(else_val),
                            ));
                        }
                        self.terminate(Terminator::Goto(join_bb));
                    }
                } else if !self.is_current_terminated() {
                    self.terminate(Terminator::Goto(join_bb));
                }

                self.current_bb = join_bb;
                match res_local {
                    Some(rl) => Operand::Copy(Place::Local(rl)),
                    None => Operand::Unit,
                }
            }
            ExprKind::EnumVariant {
                variant, fields, ..
            } => {
                let en = match &ty {
                    Type::Enum(n) | Type::Struct(n) => n.clone(),
                    _ => return Operand::Unit,
                };
                let payload_ops: Vec<Operand> = match fields {
                    EnumVariantInit::Unit => Vec::new(),
                    EnumVariantInit::Tuple(exprs) => {
                        exprs.iter().map(|e| self.lower_expr(e)).collect()
                    }
                    EnumVariantInit::Struct(sfields) => {
                        if let Some(einfo) = self.typed.enums.get(&en) {
                            if let Some(vinfo) = einfo.variants.iter().find(|v| v.name == *variant) {
                                vinfo
                                    .fields
                                    .iter()
                                    .map(|(fname, _)| {
                                        sfields
                                            .iter()
                                            .find(|(k, _)| k == fname)
                                            .map(|(_, e)| self.lower_expr(e))
                                            .unwrap_or(Operand::Unit)
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        }
                    }
                };
                self.build_enum_value(&en, variant, payload_ops)
            }
            ExprKind::Match { scrutinee, arms } => self.lower_match(scrutinee, arms, &ty),
            ExprKind::TryOp(inner) => self.lower_try(inner, &ty),
            ExprKind::MethodCall {
                receiver,
                args,
                ..
            } => {
                let Some((callee, autoref)) = self.typed.method_resolutions.get(&expr.key()).cloned()
                else {
                    return Operand::Unit;
                };
                let recv_op = if let Some(is_mut) = autoref {
                    let place = self.lower_place(receiver);
                    let recv_ty = self
                        .typed
                        .expr_types
                        .get(&receiver.key())
                        .cloned()
                        .unwrap_or(Type::I64);
                    let ref_tmp = self.alloc_temp(Type::Ref {
                        mutable: is_mut,
                        inner: Box::new(recv_ty),
                    });
                    self.push_stmt(MirStmt::Assign(
                        Place::Local(ref_tmp),
                        Rvalue::Ref {
                            mutable: is_mut,
                            place,
                        },
                    ));
                    Operand::Copy(Place::Local(ref_tmp))
                } else {
                    self.lower_expr(receiver)
                };
                let mut lowered_args = vec![recv_op];
                for a in args {
                    lowered_args.push(self.lower_expr(a));
                }
                let (resolved_callee, resolved_args) =
                    self.resolve_effectful_call(&callee, lowered_args);
                let call_ty =
                    Self::rewrite_specialized_async_frame_type(ty, &callee, &resolved_callee);
                if call_ty == Type::Unit {
                    self.push_stmt(MirStmt::Call {
                        dest: None,
                        callee: resolved_callee,
                        args: resolved_args,
                    });
                    Operand::Unit
                } else {
                    let is_copy = call_ty.is_copy();
                    let tmp = self.alloc_temp(call_ty);
                    self.push_stmt(MirStmt::Call {
                        dest: Some(tmp),
                        callee: resolved_callee,
                        args: resolved_args,
                    });
                    if is_copy {
                        Operand::Copy(Place::Local(tmp))
                    } else {
                        Operand::Move(tmp)
                    }
                }
            }
            ExprKind::CallExpr { callee, args } => {
                if let Some((call_fn, autoref)) =
                    self.typed.method_resolutions.get(&expr.key()).cloned()
                {
                    let recv_op = if let Some(is_mut) = autoref {
                        let place = self.lower_place(callee);
                        let recv_ty = self
                            .typed
                            .expr_types
                            .get(&callee.key())
                            .cloned()
                            .unwrap_or(Type::I64);
                        let ref_tmp = self.alloc_temp(Type::Ref {
                            mutable: is_mut,
                            inner: Box::new(recv_ty),
                        });
                        self.push_stmt(MirStmt::Assign(
                            Place::Local(ref_tmp),
                            Rvalue::Ref {
                                mutable: is_mut,
                                place,
                            },
                        ));
                        Operand::Copy(Place::Local(ref_tmp))
                    } else {
                        self.lower_expr(callee)
                    };
                    let mut lowered_args = vec![recv_op];
                    for a in args {
                        lowered_args.push(self.lower_expr(a));
                    }
                    if ty == Type::Unit {
                        self.push_stmt(MirStmt::Call {
                            dest: None,
                            callee: call_fn,
                            args: lowered_args,
                        });
                        return Operand::Unit;
                    } else {
                        let tmp = self.alloc_temp(ty);
                        self.push_stmt(MirStmt::Call {
                            dest: Some(tmp),
                            callee: call_fn,
                            args: lowered_args,
                        });
                        return Operand::Copy(Place::Local(tmp));
                    }
                }
                let callee_op = self.lower_expr(callee);
                let lowered_args: Vec<Operand> = args.iter().map(|a| self.lower_expr(a)).collect();
                if ty == Type::Unit {
                    self.push_stmt(MirStmt::CallIndirect {
                        dest: None,
                        callee: callee_op,
                        args: lowered_args,
                    });
                    Operand::Unit
                } else {
                    let tmp = self.alloc_temp(ty);
                    self.push_stmt(MirStmt::CallIndirect {
                        dest: Some(tmp),
                        callee: callee_op,
                        args: lowered_args,
                    });
                    Operand::Copy(Place::Local(tmp))
                }
            }
            ExprKind::Await(inner) => {
                let fut_op = self.lower_expr(inner);
                let fut_ty = self.operand_local_type(&fut_op).unwrap_or_else(|| {
                    self.typed
                        .expr_types
                        .get(&inner.key())
                        .cloned()
                        .unwrap_or(Type::Unit)
                });
                match &fut_ty {
                    Type::Struct(s) if s == "__YieldNow" => {
                        self.push_stmt(MirStmt::Call {
                            dest: None,
                            callee: async_lower::AWAIT_YIELD_MARKER.to_string(),
                            args: Vec::new(),
                        });
                        Operand::Unit
                    }
                    Type::Struct(s) if s.starts_with("__AsyncFrame_") => {
                        let sub_fn = &s["__AsyncFrame_".len()..];
                        let fut_local = self.alloc_temp(fut_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            Place::Local(fut_local),
                            Rvalue::Use(fut_op),
                        ));
                        if ty == Type::Unit {
                            self.push_stmt(MirStmt::Call {
                                dest: None,
                                callee: format!("{}{}", async_lower::AWAIT_FRAME_PREFIX, sub_fn),
                                args: vec![Operand::Move(fut_local)],
                            });
                            Operand::Unit
                        } else {
                            let res_tmp = self.alloc_temp(ty);
                            self.push_stmt(MirStmt::Call {
                                dest: Some(res_tmp),
                                callee: format!("{}{}", async_lower::AWAIT_FRAME_PREFIX, sub_fn),
                                args: vec![Operand::Move(fut_local)],
                            });
                            Operand::Copy(Place::Local(res_tmp))
                        }
                    }
                    Type::Struct(s)
                        if self.typed.functions.contains_key(&format!("__poll_{}", s)) =>
                    {
                        let fut_local = self.alloc_temp(fut_ty.clone());
                        self.push_stmt(MirStmt::Assign(
                            Place::Local(fut_local),
                            Rvalue::Use(fut_op),
                        ));
                        if ty == Type::Unit {
                            self.push_stmt(MirStmt::Call {
                                dest: None,
                                callee: format!("{}{}", async_lower::AWAIT_CUSTOM_PREFIX, s),
                                args: vec![Operand::Move(fut_local)],
                            });
                            Operand::Unit
                        } else {
                            let res_tmp = self.alloc_temp(ty);
                            self.push_stmt(MirStmt::Call {
                                dest: Some(res_tmp),
                                callee: format!("{}{}", async_lower::AWAIT_CUSTOM_PREFIX, s),
                                args: vec![Operand::Move(fut_local)],
                            });
                            Operand::Copy(Place::Local(res_tmp))
                        }
                    }
                    _ => Operand::Unit,
                }
            }
            ExprKind::CharLit(c) => Operand::ConstInt(*c as i64, Type::Char),
            ExprKind::StringInterp { parts, exprs } => {
                for e in exprs {
                    self.lower_expr(e);
                }
                Operand::ConstStr(parts.join(""))
            }
            ExprKind::PathExpr(segs) => {
                if segs.len() == 1 {
                    if let Some(lid) = self.lookup_var(&segs[0]) {
                        return if self.locals[lid].ty.is_copy() {
                            Operand::Copy(Place::Local(lid))
                        } else {
                            if let Some(node) = self.local_drops.get(&lid).cloned() {
                                self.set_drop_node_flags(&node, false);
                            }
                            Operand::Move(lid)
                        };
                    }
                } else if segs.len() >= 2 {
                    let enum_name = &segs[segs.len() - 2];
                    let var_name = &segs[segs.len() - 1];
                    if self
                        .typed
                        .enums
                        .get(enum_name)
                        .is_some_and(|ei| ei.variants.iter().any(|v| v.name == *var_name))
                    {
                        return self.build_enum_value(enum_name, var_name, Vec::new());
                    }
                }
                Operand::ConstInt(0, ty)
            }
            ExprKind::Move(inner) | ExprKind::MutArg(inner) => self.lower_expr(inner),
            ExprKind::PathCall { path, args, .. } => {
                let lowered: Vec<Operand> = args.iter().map(|a| self.lower_expr(a)).collect();
                if path.len() >= 2 {
                    let eff_name = &path[path.len() - 2];
                    let op_name = &path[path.len() - 1];
                    if self.typed.effects.contains_key(eff_name) {
                        if let Some(active) = self.lookup_active_handler(eff_name) {
                            if let Some(method_info) = self
                                .typed
                                .effect_impls
                                .get(&(active.handler_type.clone(), eff_name.clone()))
                                .and_then(|info| info.methods.get(op_name))
                                .cloned()
                            {
                                let mut call_args = Vec::with_capacity(lowered.len() + 1);
                                if method_info.has_self {
                                    if let Some(lid) = active.local_id {
                                        if active.is_ref {
                                            if method_info.self_by_ref {
                                                assert!(
                                                    !method_info.self_mutable
                                                        || active.is_mutable_ref,
                                                    "MIR soundness invariant violated: immutable `&{}` handler passed to `&mut self` effect method `{}::{}`",
                                                    active.handler_type,
                                                    eff_name,
                                                    op_name
                                                );
                                                call_args.push(Operand::Copy(Place::Local(lid)));
                                            } else {
                                                call_args.push(Operand::Copy(Place::Deref(lid)));
                                            }
                                        } else if method_info.self_by_ref {
                                            let ref_ty = Type::Ref {
                                                mutable: method_info.self_mutable,
                                                inner: Box::new(Type::Struct(
                                                    active.handler_type.clone(),
                                                )),
                                            };
                                            let ref_tmp = self.alloc_temp(ref_ty);
                                            self.push_stmt(MirStmt::Assign(
                                                Place::Local(ref_tmp),
                                                Rvalue::Ref {
                                                    mutable: method_info.self_mutable,
                                                    place: Place::Local(lid),
                                                },
                                            ));
                                            call_args.push(Operand::Copy(Place::Local(ref_tmp)));
                                        } else {
                                            call_args.push(Operand::Copy(Place::Local(lid)));
                                        }
                                    } else {
                                        // ZST handler whose method explicitly took `self`/`&self`/`&mut self`
                                        let zst_ty = Type::Struct(active.handler_type.clone());
                                        let zst_tmp = self.alloc_temp(zst_ty.clone());
                                        self.push_stmt(MirStmt::Assign(
                                            Place::Local(zst_tmp),
                                            Rvalue::StructInit {
                                                name: active.handler_type.clone(),
                                                fields: Vec::new(),
                                            },
                                        ));
                                        if method_info.self_by_ref {
                                            let ref_ty = Type::Ref {
                                                mutable: method_info.self_mutable,
                                                inner: Box::new(zst_ty),
                                            };
                                            let ref_tmp = self.alloc_temp(ref_ty);
                                            self.push_stmt(MirStmt::Assign(
                                                Place::Local(ref_tmp),
                                                Rvalue::Ref {
                                                    mutable: method_info.self_mutable,
                                                    place: Place::Local(zst_tmp),
                                                },
                                            ));
                                            call_args.push(Operand::Copy(Place::Local(ref_tmp)));
                                        } else {
                                            call_args.push(Operand::Copy(Place::Local(zst_tmp)));
                                        }
                                    }
                                }
                                call_args.extend(lowered);
                                let (resolved_callee, resolved_args) =
                                    self.resolve_effectful_call(&method_info.mangled_name, call_args);
                                let call_ty = Self::rewrite_specialized_async_frame_type(
                                    ty,
                                    &method_info.mangled_name,
                                    &resolved_callee,
                                );
                                if call_ty == Type::Unit {
                                    self.push_stmt(MirStmt::Call {
                                        dest: None,
                                        callee: resolved_callee,
                                        args: resolved_args,
                                    });
                                    return Operand::Unit;
                                } else {
                                    let is_copy = call_ty.is_copy();
                                    let tmp = self.alloc_temp(call_ty);
                                    self.push_stmt(MirStmt::Call {
                                        dest: Some(tmp),
                                        callee: resolved_callee,
                                        args: resolved_args,
                                    });
                                    return if is_copy {
                                        Operand::Copy(Place::Local(tmp))
                                    } else {
                                        Operand::Move(tmp)
                                    };
                                }
                            }
                        }
                    }
                }
                let callee = path.join("::");
                if ty == Type::Unit {
                    self.push_stmt(MirStmt::Call {
                        dest: None,
                        callee,
                        args: lowered,
                    });
                    Operand::Unit
                } else {
                    let tmp = self.alloc_temp(ty);
                    self.push_stmt(MirStmt::Call {
                        dest: Some(tmp),
                        callee,
                        args: lowered,
                    });
                    Operand::Copy(Place::Local(tmp))
                }
            }
            ExprKind::Tuple(elems) => {
                for e in elems {
                    self.lower_expr(e);
                }
                Operand::Unit
            }
            ExprKind::TupleIndex { base, .. } => {
                self.lower_expr(base);
                Operand::ConstInt(0, ty)
            }
            ExprKind::Range { start, end, .. } => {
                self.lower_expr(start);
                self.lower_expr(end);
                Operand::Unit
            }
            ExprKind::Closure { .. } => unreachable!(
                "internal compiler error: unlowered ExprKind::Closure reached MIR lowering at {:?} (expected high-level lowering to desugar closures)",
                expr.span
            ),
            ExprKind::LoopExpr(block) => {
                let body_bb = self.new_block();
                let exit_bb = self.new_block();
                self.blocks[body_bb].is_loop_header = true;
                self.terminate(Terminator::Goto(body_bb));
                self.loop_stack.push(LoopTargets {
                    continue_bb: body_bb,
                    break_bb: exit_bb,
                    scope_depth: self.scope_drops.len(),
                });
                self.current_bb = body_bb;
                self.lower_block(block);
                if !self.is_current_terminated() {
                    self.blocks[self.current_bb].loop_latch_target = Some(body_bb);
                    self.terminate(Terminator::Goto(body_bb));
                }
                self.loop_stack.pop();
                self.current_bb = exit_bb;
                Operand::Unit
            }
            ExprKind::TryCatch {
                try_block,
                catch_pat,
                catch_block,
            } => {
                let err_ty = self
                    .typed
                    .try_catch_err_types
                    .get(&expr.key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let err_local = self.alloc_temp(err_ty.clone());
                let res_local = if ty != Type::Unit && ty != Type::Never {
                    Some(self.alloc_temp(ty.clone()))
                } else {
                    None
                };
                let catch_bb = self.new_block();
                let merge_bb = self.new_block();
                let scope_depth = self.scope_drops.len();

                self.try_catch_stack.push(TryCatchTarget {
                    catch_bb,
                    err_local,
                    err_ty: err_ty.clone(),
                    scope_depth,
                });
                let try_val = self.lower_block(try_block);
                self.try_catch_stack.pop();

                if !self.is_current_terminated() {
                    if let Some(rl) = res_local {
                        let v = try_val.unwrap_or(Operand::Unit);
                        self.push_stmt(MirStmt::Assign(Place::Local(rl), Rvalue::Use(v)));
                    }
                    self.terminate(Terminator::Goto(merge_bb));
                }

                self.current_bb = catch_bb;
                self.scopes.push(HashMap::new());
                self.scope_drops.push(Vec::new());
                self.bind_catch_pattern(catch_pat, err_local, &err_ty);
                let catch_val = self.lower_block(catch_block);
                if !self.is_current_terminated() {
                    if let Some(rl) = res_local {
                        let v = catch_val.unwrap_or(Operand::Unit);
                        self.push_stmt(MirStmt::Assign(Place::Local(rl), Rvalue::Use(v)));
                    }
                    let popped_drops = self.scope_drops.pop().unwrap_or_default();
                    for lid in popped_drops.into_iter().rev() {
                        self.emit_drop_for_local(lid);
                    }
                    self.scopes.pop();
                    self.terminate(Terminator::Goto(merge_bb));
                } else {
                    self.scope_drops.pop();
                    self.scopes.pop();
                }

                self.current_bb = merge_bb;
                if let Some(rl) = res_local {
                    if ty.is_copy() {
                        Operand::Copy(Place::Local(rl))
                    } else {
                        Operand::Move(rl)
                    }
                } else {
                    Operand::Unit
                }
            }
            ExprKind::Provide { bindings, body } => {
                self.scopes.push(HashMap::new());
                self.scope_drops.push(Vec::new());
                self.active_handlers.push(HashMap::new());
                let drop_depth = self.scope_drops.len() - 1;

                for (eff_path, binding_expr) in bindings {
                    let val = self.lower_expr(binding_expr);
                    let binding_ty = self
                        .typed
                        .expr_types
                        .get(&binding_expr.key())
                        .cloned()
                        .unwrap_or(Type::Unit);
                    let (is_ref, is_mutable_ref) = match &binding_ty {
                        Type::Ref { mutable, .. } => (true, *mutable),
                        _ => (false, false),
                    };
                    if let (Some(eff_name), Some(handler_type)) =
                        (eff_path.last(), extract_mir_handler_type(&binding_ty))
                    {
                        if !is_ref && is_zst_handler(&handler_type, self.typed) {
                            if let Some(frame) = self.active_handlers.last_mut() {
                                frame.insert(
                                    eff_name.clone(),
                                    ActiveHandler {
                                        handler_type,
                                        local_id: None,
                                        is_ref: false,
                                        is_mutable_ref: false,
                                    },
                                );
                            }
                        } else {
                            let lid = self.alloc_local(
                                format!("__provide_handler_{}", eff_name),
                                binding_ty.clone(),
                            );
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(lid),
                                Rvalue::Use(val),
                            ));
                            self.register_droppable_local(lid, &binding_ty, drop_depth);
                            if let Some(frame) = self.active_handlers.last_mut() {
                                frame.insert(
                                    eff_name.clone(),
                                    ActiveHandler {
                                        handler_type,
                                        local_id: Some(lid),
                                        is_ref,
                                        is_mutable_ref,
                                    },
                                );
                            }
                        }
                    }
                }

                let res = self.lower_block(body);
                if !self.is_current_terminated() {
                    self.emit_drops_for_top_scope();
                }
                self.active_handlers.pop();
                self.scopes.pop();
                self.scope_drops.pop();
                res.unwrap_or(Operand::Unit)
            }
        }
    }

    fn lower_simd_call(&mut self, callee: &str, args: &[Expr], ty: Type) -> Operand {
        if let Some(feat) = callee.strip_prefix("cpu_has_") {
            let tmp = self.alloc_temp(Type::Bool);
            self.push_stmt(MirStmt::Assign(
                Place::Local(tmp),
                Rvalue::SimdOp(Box::new(SimdOp::CpuFeature(feat.to_string()))),
            ));
            return Operand::Copy(Place::Local(tmp));
        }

        let arr_len_from_ref = |expr: &Expr| -> usize {
            match self.typed.expr_types.get(&expr.key()) {
                Some(Type::Ref { inner, .. }) => match inner.as_ref() {
                    Type::Array { len, .. } => *len,
                    _ => 0,
                },
                _ => 0,
            }
        };

        let extract_indices = |expr: &Expr| -> Vec<i32> {
            match &expr.kind {
                ExprKind::ArrayLit(items) => items
                    .iter()
                    .map(|it| match it.kind {
                        ExprKind::IntLit(v) => v as i32,
                        _ => 0,
                    })
                    .collect(),
                _ => Vec::new(),
            }
        };

        match callee {
            "simd_store" => {
                let arr_len = arr_len_from_ref(&args[0]);
                let vec_ty = self
                    .typed
                    .expr_types
                    .get(&args[2].key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let base_ptr = self.lower_expr(&args[0]);
                let offset = self.lower_expr(&args[1]);
                let value = self.lower_expr(&args[2]);
                self.push_stmt(MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask: None,
                    value,
                    arr_len,
                    vec_ty,
                });
                return Operand::Unit;
            }
            "simd_store_masked" => {
                let arr_len = arr_len_from_ref(&args[0]);
                let vec_ty = self
                    .typed
                    .expr_types
                    .get(&args[3].key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                let base_ptr = self.lower_expr(&args[0]);
                let offset = self.lower_expr(&args[1]);
                let mask = self.lower_expr(&args[2]);
                let value = self.lower_expr(&args[3]);
                self.push_stmt(MirStmt::SimdStore {
                    base_ptr,
                    offset,
                    mask: Some(mask),
                    value,
                    arr_len,
                    vec_ty,
                });
                return Operand::Unit;
            }
            _ => {}
        }

        let op = match callee {
            "simd_splat" => SimdOp::Splat {
                value: self.lower_expr(&args[0]),
                vec_ty: ty.clone(),
            },
            "simd_from_array" => SimdOp::FromArray {
                array: self.lower_expr(&args[0]),
                vec_ty: ty.clone(),
            },
            "simd_to_array" => {
                let vec_ty = self
                    .typed
                    .expr_types
                    .get(&args[0].key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                SimdOp::ToArray {
                    vector: self.lower_expr(&args[0]),
                    vec_ty,
                }
            }
            "simd_extract" => {
                let vec_ty = self
                    .typed
                    .expr_types
                    .get(&args[0].key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                SimdOp::Extract {
                    vector: self.lower_expr(&args[0]),
                    lane: self.lower_expr(&args[1]),
                    vec_ty,
                }
            }
            "simd_insert" => SimdOp::Insert {
                vector: self.lower_expr(&args[0]),
                lane: self.lower_expr(&args[1]),
                value: self.lower_expr(&args[2]),
                vec_ty: ty.clone(),
            },
            "simd_fma" => SimdOp::Fma {
                a: self.lower_expr(&args[0]),
                b: self.lower_expr(&args[1]),
                c: self.lower_expr(&args[2]),
                vec_ty: ty.clone(),
            },
            "simd_eq" | "simd_ne" | "simd_lt" | "simd_le" | "simd_gt" | "simd_ge" => {
                let cmp_op = match callee {
                    "simd_eq" => BinaryOp::Eq,
                    "simd_ne" => BinaryOp::Ne,
                    "simd_lt" => BinaryOp::Lt,
                    "simd_le" => BinaryOp::Le,
                    "simd_gt" => BinaryOp::Gt,
                    "simd_ge" => BinaryOp::Ge,
                    _ => unreachable!(),
                };
                let vec_ty = self
                    .typed
                    .expr_types
                    .get(&args[0].key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                SimdOp::Cmp {
                    op: cmp_op,
                    lhs: self.lower_expr(&args[0]),
                    rhs: self.lower_expr(&args[1]),
                    vec_ty,
                }
            }
            "simd_select" => SimdOp::Select {
                mask: self.lower_expr(&args[0]),
                on_true: self.lower_expr(&args[1]),
                on_false: self.lower_expr(&args[2]),
                vec_ty: ty.clone(),
            },
            "simd_any" | "simd_all" | "simd_bitmask" => {
                let lanes = match self.typed.expr_types.get(&args[0].key()) {
                    Some(Type::Simd { lanes, .. }) => *lanes,
                    _ => 4,
                };
                let mask = self.lower_expr(&args[0]);
                match callee {
                    "simd_any" => SimdOp::MaskAny { mask, lanes },
                    "simd_all" => SimdOp::MaskAll { mask, lanes },
                    _ => SimdOp::MaskBitmask { mask, lanes },
                }
            }
            "simd_reduce_add"
            | "simd_reduce_mul"
            | "simd_reduce_min"
            | "simd_reduce_max"
            | "simd_reduce_and"
            | "simd_reduce_or"
            | "simd_reduce_xor" => {
                let rop = match callee {
                    "simd_reduce_add" => SimdReduceOp::Add,
                    "simd_reduce_mul" => SimdReduceOp::Mul,
                    "simd_reduce_min" => SimdReduceOp::Min,
                    "simd_reduce_max" => SimdReduceOp::Max,
                    "simd_reduce_and" => SimdReduceOp::And,
                    "simd_reduce_or" => SimdReduceOp::Or,
                    _ => SimdReduceOp::Xor,
                };
                let vec_ty = self
                    .typed
                    .expr_types
                    .get(&args[0].key())
                    .cloned()
                    .unwrap_or(Type::Unit);
                SimdOp::Reduce {
                    op: rop,
                    vector: self.lower_expr(&args[0]),
                    vec_ty,
                }
            }
            "simd_shuffle" => SimdOp::Shuffle {
                a: self.lower_expr(&args[0]),
                b: self.lower_expr(&args[1]),
                indices: extract_indices(&args[2]),
                vec_ty: ty.clone(),
            },
            "simd_swizzle" => {
                let a = self.lower_expr(&args[0]);
                let b = a.clone();
                SimdOp::Shuffle {
                    a,
                    b,
                    indices: extract_indices(&args[1]),
                    vec_ty: ty.clone(),
                }
            }
            "simd_load" => {
                let arr_len = arr_len_from_ref(&args[0]);
                SimdOp::Load {
                    base_ptr: self.lower_expr(&args[0]),
                    offset: self.lower_expr(&args[1]),
                    arr_len,
                    vec_ty: ty.clone(),
                }
            }
            "simd_load_masked" => {
                let arr_len = arr_len_from_ref(&args[0]);
                SimdOp::MaskedLoad {
                    base_ptr: self.lower_expr(&args[0]),
                    offset: self.lower_expr(&args[1]),
                    mask: self.lower_expr(&args[2]),
                    default: self.lower_expr(&args[3]),
                    arr_len,
                    vec_ty: ty.clone(),
                }
            }
            _ => unreachable!("unhandled simd intrinsic `{}`", callee),
        };

        let tmp = self.alloc_temp(ty);
        self.push_stmt(MirStmt::Assign(
            Place::Local(tmp),
            Rvalue::SimdOp(Box::new(op)),
        ));
        Operand::Copy(Place::Local(tmp))
    }

    fn zero_operand_for_type(&mut self, ty: &Type) -> Operand {
        let norm = normalize_mir_type(ty);
        match norm {
            Type::I8 | Type::U8 | Type::I16 | Type::U16 | Type::I32 | Type::U32 | Type::I64
            | Type::U64 => Operand::ConstInt(0, norm),
            Type::F32 | Type::F64 => Operand::ConstFloat(0.0, norm),
            Type::Bool => Operand::ConstBool(false),
            Type::Str => Operand::ConstStr(String::new()),
            Type::Unit | Type::Error => Operand::Unit,
            Type::Struct(ref sname) => {
                let fields_spec: Vec<(String, Type)> = self
                    .layouts
                    .get(sname)
                    .map(|sl| sl.fields.iter().map(|f| (f.name.clone(), f.ty.clone())).collect())
                    .unwrap_or_default();
                let mut init_fields = Vec::with_capacity(fields_spec.len());
                for (fname, fty) in fields_spec {
                    let z = self.zero_operand_for_type(&fty);
                    init_fields.push((fname, z));
                }
                let tmp = self.alloc_temp(Type::Struct(sname.clone()));
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::StructInit {
                        name: sname.clone(),
                        fields: init_fields,
                    },
                ));
                Operand::Move(tmp)
            }
            Type::Array { ref elem, len } => {
                let z = self.zero_operand_for_type(elem);
                let tmp = self.alloc_temp(norm.clone());
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::ArrayRepeat {
                        value: z,
                        len,
                        elem_ty: (**elem).clone(),
                    },
                ));
                Operand::Copy(Place::Local(tmp))
            }
            _ => Operand::ConstInt(0, Type::U64),
        }
    }

    fn build_enum_value(&mut self, enum_name: &str, variant: &str, payload_ops: Vec<Operand>) -> Operand {
        let Some(einfo) = self.typed.enums.get(enum_name) else {
            return Operand::Unit;
        };
        let Some(vinfo) = einfo.variants.iter().find(|v| v.name == variant) else {
            return Operand::Unit;
        };
        let active_tag = vinfo.tag;
        let mut struct_fields = vec![("_tag".to_string(), Operand::ConstInt(active_tag, Type::I64))];
        for v in &einfo.variants {
            for (fi, (_, fty)) in v.fields.iter().enumerate() {
                let fname = format!("_v{}_{}", v.tag, fi);
                let op = if v.tag == active_tag {
                    payload_ops
                        .get(fi)
                        .cloned()
                        .unwrap_or_else(|| self.zero_operand_for_type(fty))
                } else {
                    self.zero_operand_for_type(fty)
                };
                struct_fields.push((fname, op));
            }
        }
        let tmp = self.alloc_temp(Type::Struct(enum_name.to_string()));
        self.push_stmt(MirStmt::Assign(
            Place::Local(tmp),
            Rvalue::StructInit {
                name: enum_name.to_string(),
                fields: struct_fields,
            },
        ));
        Operand::Move(tmp)
    }

    fn lower_match(&mut self, scrutinee: &Expr, arms: &[MatchArm], result_ty: &Type) -> Operand {
        self.lower_match_decision_tree(scrutinee, arms, result_ty)
    }

    fn emit_tag_eq(&mut self, scrut_lid: LocalId, enum_name: &str, tag: i64) -> Operand {
        let tag_tmp = self.alloc_temp(Type::I64);
        self.push_stmt(MirStmt::Assign(
            Place::Local(tag_tmp),
            Rvalue::Use(Operand::Copy(Place::Field {
                base: Box::new(Place::Local(scrut_lid)),
                struct_name: enum_name.to_string(),
                field: "_tag".to_string(),
                through_ptr: false,
            })),
        ));
        let cmp = self.alloc_temp(Type::Bool);
        self.push_stmt(MirStmt::Assign(
            Place::Local(cmp),
            Rvalue::Binary(
                BinaryOp::Eq,
                Operand::Copy(Place::Local(tag_tmp)),
                Operand::ConstInt(tag, Type::I64),
            ),
        ));
        Operand::Copy(Place::Local(cmp))
    }

    fn wrap_return_value(&mut self, val: Option<Operand>) -> Option<Operand> {
        if let Some(res_en) = self.fails_result_enum.clone() {
            let ok_fields_empty = self
                .typed
                .enums
                .get(&res_en)
                .and_then(|ei| ei.variants.iter().find(|v| v.name == "Ok"))
                .map(|v| v.fields.is_empty())
                .unwrap_or(true);
            let payload = if ok_fields_empty {
                Vec::new()
            } else {
                vec![val.unwrap_or(Operand::Unit)]
            };
            Some(self.build_enum_value(&res_en, "Ok", payload))
        } else {
            val
        }
    }

    fn bind_catch_pattern(&mut self, pat: &Pattern, err_local: LocalId, err_ty: &Type) {
        if let PatternKind::Binding { name, .. } = &pat.kind {
            if *err_ty == Type::Unit {
                let lid = self.alloc_local(name.clone(), Type::Unit);
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name.clone(), lid);
                }
            } else {
                let lid = self.alloc_local(name.clone(), normalize_mir_type(err_ty));
                self.push_stmt(MirStmt::Assign(
                    Place::Local(lid),
                    Rvalue::Use(Operand::Copy(Place::Local(err_local))),
                ));
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name.clone(), lid);
                }
                let scope_idx = self.scope_drops.len().saturating_sub(1);
                self.register_droppable_local(lid, err_ty, scope_idx);
            }
        }
    }

    fn coerce_error_payload(
        &mut self,
        extracted: Option<(Operand, Type)>,
        target_err_ty: &Type,
    ) -> Operand {
        if *target_err_ty == Type::Unit {
            return Operand::Unit;
        }
        let Some((op, src_ty)) = extracted else {
            return self.zero_operand_for_type(target_err_ty);
        };
        if normalize_mir_type(&src_ty) == normalize_mir_type(target_err_ty) {
            return op;
        }
        let Type::Enum(ref target_en) = *target_err_ty else {
            return op;
        };
        let Some(target_info) = self.typed.enums.get(target_en).cloned() else {
            return op;
        };
        // Case A: src_ty is a single error type that matches one variant of target_en
        let norm_src = normalize_mir_type(&src_ty);
        if let Some(tv) = target_info.variants.iter().find(|v| {
            v.fields
                .first()
                .map(|(_, ft)| normalize_mir_type(ft) == norm_src)
                .unwrap_or(false)
        }) {
            return self.build_enum_value(target_en, &tv.name, vec![op]);
        }
        // Case B: src_ty is a narrower __FailsUnion_* enum being widened into target_en
        if let Type::Enum(ref src_en) = src_ty {
            if src_en.starts_with("__FailsUnion_") {
                if let Some(src_info) = self.typed.enums.get(src_en).cloned() {
                    let src_lid = self.alloc_temp(src_ty.clone());
                    self.push_stmt(MirStmt::Assign(Place::Local(src_lid), Rvalue::Use(op)));
                    let out_lid = self.alloc_temp(target_err_ty.clone());
                    let done_bb = self.new_block();
                    for sv in &src_info.variants {
                        let is_sv = self.emit_tag_eq(src_lid, src_en, sv.tag);
                        let match_bb = self.new_block();
                        let next_bb = self.new_block();
                        self.terminate(Terminator::Branch {
                            cond: is_sv,
                            then_bb: match_bb,
                            else_bb: next_bb,
                        });
                        self.current_bb = match_bb;
                        if let Some((_, sv_fty)) = sv.fields.first() {
                            let sv_val = self.alloc_temp(sv_fty.clone());
                            self.push_stmt(MirStmt::Assign(
                                Place::Local(sv_val),
                                Rvalue::Use(Operand::Copy(Place::Field {
                                    base: Box::new(Place::Local(src_lid)),
                                    struct_name: src_en.clone(),
                                    field: format!("_v{}_0", sv.tag),
                                    through_ptr: false,
                                })),
                            ));
                            let norm_sv = normalize_mir_type(sv_fty);
                            if let Some(tv) = target_info.variants.iter().find(|v| {
                                v.fields
                                    .first()
                                    .map(|(_, ft)| normalize_mir_type(ft) == norm_sv)
                                    .unwrap_or(false)
                            }) {
                                let widened = self.build_enum_value(
                                    target_en,
                                    &tv.name,
                                    vec![Operand::Copy(Place::Local(sv_val))],
                                );
                                self.push_stmt(MirStmt::Assign(
                                    Place::Local(out_lid),
                                    Rvalue::Use(widened),
                                ));
                            }
                        }
                        self.terminate(Terminator::Goto(done_bb));
                        self.current_bb = next_bb;
                    }
                    self.terminate(Terminator::Unreachable);
                    self.current_bb = done_bb;
                    return Operand::Copy(Place::Local(out_lid));
                }
            }
        }
        op
    }

    fn lower_try(&mut self, inner: &Expr, unwrapped_ty: &Type) -> Operand {
        let inner_ty = self
            .typed
            .expr_types
            .get(&inner.key())
            .cloned()
            .unwrap_or(Type::Unit);
        let val_op = self.lower_expr(inner);
        let Type::Enum(ref inner_en) = inner_ty else {
            return val_op;
        };
        let Some(inner_info) = self.typed.enums.get(inner_en) else {
            return Operand::Unit;
        };
        let is_result = inner_info.variants.iter().any(|v| v.name == "Ok")
            && inner_info.variants.iter().any(|v| v.name == "Err");
        let (ok_variant_name, err_variant_name) = if is_result {
            ("Ok", "Err")
        } else {
            ("Some", "None")
        };
        let ok_tag = inner_info
            .variants
            .iter()
            .find(|v| v.name == ok_variant_name)
            .map(|v| v.tag)
            .unwrap_or(0);
        let err_tag = inner_info
            .variants
            .iter()
            .find(|v| v.name == err_variant_name)
            .map(|v| v.tag)
            .unwrap_or(1);
        let err_field_ty = inner_info
            .variants
            .iter()
            .find(|v| v.name == err_variant_name)
            .and_then(|v| v.fields.first())
            .map(|(_, t)| t.clone());

        let val_lid = self.alloc_temp(inner_ty.clone());
        self.push_stmt(MirStmt::Assign(
            Place::Local(val_lid),
            Rvalue::Use(val_op),
        ));

        let is_ok = self.emit_tag_eq(val_lid, inner_en, ok_tag);
        let ok_bb = self.new_block();
        let err_bb = self.new_block();
        self.terminate(Terminator::Branch {
            cond: is_ok,
            then_bb: ok_bb,
            else_bb: err_bb,
        });

        // Error propagation branch
        self.current_bb = err_bb;
        let extracted_err = if let Some(ety) = err_field_ty {
            let err_val = self.alloc_temp(ety.clone());
            self.push_stmt(MirStmt::Assign(
                Place::Local(err_val),
                Rvalue::Use(Operand::Copy(Place::Field {
                    base: Box::new(Place::Local(val_lid)),
                    struct_name: inner_en.clone(),
                    field: format!("_v{}_0", err_tag),
                    through_ptr: false,
                })),
            ));
            Some((Operand::Copy(Place::Local(err_val)), ety))
        } else {
            None
        };

        if let Some(target) = self.try_catch_stack.last().cloned() {
            if target.err_ty != Type::Unit {
                let coerced = self.coerce_error_payload(extracted_err, &target.err_ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(target.err_local),
                    Rvalue::Use(coerced),
                ));
            }
            self.emit_drops_from_depth(target.scope_depth);
            self.terminate(Terminator::Goto(target.catch_bb));
        } else {
            let ret_en = match &self.return_type {
                Type::Enum(en) | Type::Struct(en) => en.clone(),
                _ => inner_en.clone(),
            };
            let ret_err_ty = self
                .typed
                .enums
                .get(&ret_en)
                .and_then(|ei| ei.variants.iter().find(|v| v.name == err_variant_name))
                .and_then(|v| v.fields.first())
                .map(|(_, t)| t.clone());
            let err_ret_op = if let Some(target_ety) = ret_err_ty {
                let coerced = self.coerce_error_payload(extracted_err, &target_ety);
                self.build_enum_value(&ret_en, err_variant_name, vec![coerced])
            } else {
                self.build_enum_value(&ret_en, err_variant_name, Vec::new())
            };
            self.emit_drops_from_depth(0);
            self.terminate(Terminator::Return(Some(err_ret_op)));
        }

        // Unwrapped success branch
        self.current_bb = ok_bb;
        if *unwrapped_ty == Type::Unit {
            Operand::Unit
        } else {
            let out_tmp = self.alloc_temp(unwrapped_ty.clone());
            self.push_stmt(MirStmt::Assign(
                Place::Local(out_tmp),
                Rvalue::Use(Operand::Copy(Place::Field {
                    base: Box::new(Place::Local(val_lid)),
                    struct_name: inner_en.clone(),
                    field: format!("_v{}_0", ok_tag),
                    through_ptr: false,
                })),
            ));
            Operand::Copy(Place::Local(out_tmp))
        }
    }
}

impl fmt::Display for MirProgram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for func in &self.functions {
            write!(f, "fn {}(", func.name)?;
            for (i, &pid) in func.params.iter().enumerate() {
                if i > 0 {
                    write!(f, ", ")?;
                }
                let decl = &func.locals[pid];
                write!(f, "_{}: {}", decl.id, decl.ty)?;
            }
            writeln!(f, ") -> {} {{", func.return_type)?;
            for decl in &func.locals {
                writeln!(f, "    let _{} /* {} */: {};", decl.id, decl.name, decl.ty)?;
            }
            for bb in &func.blocks {
                writeln!(f, "  bb{}:", bb.id)?;
                for s in &bb.stmts {
                    writeln!(f, "    {:?}", s)?;
                }
                writeln!(f, "    {:?}", bb.terminator)?;
            }
            writeln!(f, "}}\n")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod short_circuit_tests {
    use super::*;
    use ichor_ast::{
        Block, Expr, ExprKind, FnDef, Item, LocalExprId, ModuleId, Param, ParamMode, Program,
        Stmt, StmtKind, TypeExpr, TypeExprKind, Visibility,
    };
    use ichor_typeck::{check_program, Type};

    fn named_ty(name: &str) -> TypeExpr {
        TypeExpr {
            kind: TypeExprKind::Named(name.to_string()),
            span: Default::default(),
        }
    }

    fn make_expr(id: u32, kind: ExprKind) -> Expr {
        Expr {
            id: LocalExprId(id),
            module_id: ModuleId(0),
            kind,
            span: Default::default(),
        }
    }

    fn make_fn(name: &str, params: Vec<(&str, TypeExpr)>, ret: TypeExpr, stmts: Vec<Stmt>) -> Item {
        Item::Function(FnDef {
            attrs: Vec::new(),
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            name: name.to_string(),
            generics: Vec::new(),
            params: params
                .into_iter()
                .map(|(n, ty)| Param {
                    name: n.to_string(),
                    mutable: false,
                    mode: ParamMode::default(),
                    ty,
                    span: Default::default(),
                })
                .collect(),
            return_type: Some(ret),
            fails: Vec::new(),
            needs: Vec::new(),
            where_bounds: Vec::new(),
            body: Block {
                stmts,
                tail_expr: None,
                span: Default::default(),
            },
            span: Default::default(),
        })
    }

    #[test]
    fn logical_and_lowers_to_short_circuit_branch() {
        // fn rhs_fn() -> bool { return true; }
        // fn f(a: bool) -> bool { return a && rhs_fn(); }
        let prog = Program {
            items: vec![
                make_fn(
                    "rhs_fn",
                    vec![],
                    named_ty("bool"),
                    vec![Stmt {
                        kind: StmtKind::Return(Some(make_expr(1, ExprKind::BoolLit(true)))),
                        span: Default::default(),
                    }],
                ),
                make_fn(
                    "f",
                    vec![("a", named_ty("bool"))],
                    named_ty("bool"),
                    vec![Stmt {
                        kind: StmtKind::Return(Some(make_expr(
                            4,
                            ExprKind::Binary {
                                op: BinaryOp::And,
                                lhs: Box::new(make_expr(2, ExprKind::Ident("a".to_string()))),
                                rhs: Box::new(make_expr(
                                    3,
                                    ExprKind::Call {
                                        callee: "rhs_fn".to_string(),
                                        type_args: Vec::new(),
                                        args: Vec::new(),
                                    },
                                )),
                            },
                        ))),
                        span: Default::default(),
                    }],
                ),
            ],
        };

        let typed = check_program(&prog).expect("typeck should succeed");
        let mir = lower_program(&prog, &typed);
        let f_fn = mir
            .functions
            .iter()
            .find(|f| f.name == "f")
            .expect("function f");

        // Entry block must branch before calling rhs_fn; rhs_fn must be inside the then_bb.
        let entry = &f_fn.blocks[0];
        let (then_bb, else_bb) = match &entry.terminator {
            Terminator::Branch {
                then_bb, else_bb, ..
            } => (*then_bb, *else_bb),
            other => panic!("expected Branch terminator for &&, got {:?}", other),
        };

        let rhs_has_call = f_fn.blocks[then_bb].stmts.iter().any(|s| {
            matches!(s, MirStmt::Call { callee, .. } if callee == "rhs_fn")
        });
        assert!(rhs_has_call, "rhs_fn call must be guarded inside then_bb");

        let short_assigns_false = f_fn.blocks[else_bb].stmts.iter().any(|s| {
            matches!(
                s,
                MirStmt::Assign(_, Rvalue::Use(Operand::ConstBool(false)))
            )
        });
        assert!(
            short_assigns_false,
            "short-circuit else_bb for && must assign false"
        );

        // No eager Rvalue::Binary(BinaryOp::And, ..) should be emitted.
        for bb in &f_fn.blocks {
            for s in &bb.stmts {
                assert!(
                    !matches!(s, MirStmt::Assign(_, Rvalue::Binary(BinaryOp::And, _, _))),
                    "unexpected eager BinaryOp::And in MIR: {:?}",
                    s
                );
            }
        }
    }

    #[test]
    fn logical_or_lowers_to_short_circuit_branch() {
        // fn rhs_fn() -> bool { return false; }
        // fn f(a: bool) -> bool { return a || rhs_fn(); }
        let prog = Program {
            items: vec![
                make_fn(
                    "rhs_fn",
                    vec![],
                    named_ty("bool"),
                    vec![Stmt {
                        kind: StmtKind::Return(Some(make_expr(1, ExprKind::BoolLit(false)))),
                        span: Default::default(),
                    }],
                ),
                make_fn(
                    "f",
                    vec![("a", named_ty("bool"))],
                    named_ty("bool"),
                    vec![Stmt {
                        kind: StmtKind::Return(Some(make_expr(
                            4,
                            ExprKind::Binary {
                                op: BinaryOp::Or,
                                lhs: Box::new(make_expr(2, ExprKind::Ident("a".to_string()))),
                                rhs: Box::new(make_expr(
                                    3,
                                    ExprKind::Call {
                                        callee: "rhs_fn".to_string(),
                                        type_args: Vec::new(),
                                        args: Vec::new(),
                                    },
                                )),
                            },
                        ))),
                        span: Default::default(),
                    }],
                ),
            ],
        };

        let typed = check_program(&prog).expect("typeck should succeed");
        let mir = lower_program(&prog, &typed);
        let f_fn = mir
            .functions
            .iter()
            .find(|f| f.name == "f")
            .expect("function f");

        let entry = &f_fn.blocks[0];
        let (then_bb, else_bb) = match &entry.terminator {
            Terminator::Branch {
                then_bb, else_bb, ..
            } => (*then_bb, *else_bb),
            other => panic!("expected Branch terminator for ||, got {:?}", other),
        };

        let short_assigns_true = f_fn.blocks[then_bb].stmts.iter().any(|s| {
            matches!(s, MirStmt::Assign(_, Rvalue::Use(Operand::ConstBool(true))))
        });
        assert!(
            short_assigns_true,
            "short-circuit then_bb for || must assign true"
        );

        let rhs_has_call = f_fn.blocks[else_bb].stmts.iter().any(|s| {
            matches!(s, MirStmt::Call { callee, .. } if callee == "rhs_fn")
        });
        assert!(rhs_has_call, "rhs_fn call must be guarded inside else_bb");

        for bb in &f_fn.blocks {
            for s in &bb.stmts {
                assert!(
                    !matches!(s, MirStmt::Assign(_, Rvalue::Binary(BinaryOp::Or, _, _))),
                    "unexpected eager BinaryOp::Or in MIR: {:?}",
                    s
                );
            }
        }
    }

    #[test]
    fn rhs_droppable_local_is_only_dropped_on_rhs_path() {
        // fn f(a: bool) -> bool {
        //     return a && { let b = box_new(42); true };
        // }
        let rhs_block = ExprKind::BlockExpr(Block {
            stmts: vec![Stmt {
                kind: StmtKind::Let {
                    name: "b".to_string(),
                    mutable: false,
                    ty: None,
                    init: make_expr(
                        10,
                        ExprKind::Call {
                            callee: "box_new".to_string(),
                            type_args: Vec::new(),
                            args: vec![make_expr(11, ExprKind::IntLit(42))],
                        },
                    ),
                },
                span: Default::default(),
            }],
            tail_expr: Some(Box::new(make_expr(12, ExprKind::BoolLit(true)))),
            span: Default::default(),
        });

        let prog = Program {
            items: vec![make_fn(
                "f",
                vec![("a", named_ty("bool"))],
                named_ty("bool"),
                vec![Stmt {
                    kind: StmtKind::Return(Some(make_expr(
                        14,
                        ExprKind::Binary {
                            op: BinaryOp::And,
                            lhs: Box::new(make_expr(13, ExprKind::Ident("a".to_string()))),
                            rhs: Box::new(make_expr(15, rhs_block)),
                        },
                    ))),
                    span: Default::default(),
                }],
            )],
        };

        let typed = check_program(&prog).expect("typeck should succeed");
        let mir = lower_program(&prog, &typed);
        let f_fn = mir
            .functions
            .iter()
            .find(|f| f.name == "f")
            .expect("function f");

        let (rhs_bb, short_bb) = match &f_fn.blocks[0].terminator {
            Terminator::Branch {
                then_bb, else_bb, ..
            } => (*then_bb, *else_bb),
            other => panic!("expected Branch terminator, got {:?}", other),
        };

        // The short_bb must go directly to join_bb and then Return without any Drop.
        let join_bb = match f_fn.blocks[short_bb].terminator {
            Terminator::Goto(target) => target,
            ref other => panic!("expected Goto from short_bb, got {:?}", other),
        };

        let short_has_drop = f_fn.blocks[short_bb]
            .stmts
            .iter()
            .any(|s| matches!(s, MirStmt::Drop { .. }));
        let join_has_drop = f_fn.blocks[join_bb]
            .stmts
            .iter()
            .any(|s| matches!(s, MirStmt::Drop { .. }));
        assert!(!short_has_drop, "short-circuit path must not drop rhs box");
        assert!(!join_has_drop, "join block must not drop rhs box");

        // The Drop for `b` must exist in a block reachable from rhs_bb before join_bb.
        let mut has_box_drop = false;
        for bb in &f_fn.blocks {
            if bb.id != short_bb
                && bb.id != join_bb
                && bb.stmts.iter().any(|s| {
                    matches!(s, MirStmt::Drop { ty, .. } if matches!(ty, Type::Box(_)))
                })
            {
                has_box_drop = true;
            }
        }
        assert!(
            has_box_drop,
            "rhs box drop must be emitted on the rhs path (starting at bb{})",
            rhs_bb
        );
    }

    #[test]
    fn mir_lowers_evaluated_const_and_static_initializers_including_char() {
        let prog = Program {
            items: vec![
                Item::Const(ConstDef {
                    visibility: Visibility::Private,
                    name: "BASE".to_string(),
                    ty: named_ty("i64"),
                    init: make_expr(
                        3,
                        ExprKind::Binary {
                            op: BinaryOp::Shl,
                            lhs: Box::new(make_expr(1, ExprKind::IntLit(3))),
                            rhs: Box::new(make_expr(2, ExprKind::IntLit(4))),
                        },
                    ),
                    span: Default::default(),
                }),
                Item::Static(StaticDef {
                    visibility: Visibility::Private,
                    mutable: false,
                    name: "DERIVED".to_string(),
                    ty: named_ty("i64"),
                    init: make_expr(
                        6,
                        ExprKind::Binary {
                            op: BinaryOp::Add,
                            lhs: Box::new(make_expr(4, ExprKind::Ident("BASE".to_string()))),
                            rhs: Box::new(make_expr(5, ExprKind::IntLit(2))),
                        },
                    ),
                    span: Default::default(),
                }),
                Item::Const(ConstDef {
                    visibility: Visibility::Private,
                    name: "CH".to_string(),
                    ty: named_ty("char"),
                    init: make_expr(7, ExprKind::CharLit('A')),
                    span: Default::default(),
                }),
                Item::Static(StaticDef {
                    visibility: Visibility::Private,
                    mutable: false,
                    name: "NOT_FALSE".to_string(),
                    ty: named_ty("bool"),
                    init: make_expr(
                        9,
                        ExprKind::Unary {
                            op: UnaryOp::Not,
                            expr: Box::new(make_expr(8, ExprKind::BoolLit(false))),
                        },
                    ),
                    span: Default::default(),
                }),
            ],
        };

        let typed = check_program(&prog).expect("typeck should succeed");
        let mir = lower_program(&prog, &typed);

        let base = mir.statics.iter().find(|s| s.name == "BASE").unwrap();
        assert_eq!(base.init_int, 48);
        let derived = mir.statics.iter().find(|s| s.name == "DERIVED").unwrap();
        assert_eq!(derived.init_int, 50);
        let ch = mir.statics.iter().find(|s| s.name == "CH").unwrap();
        assert_eq!(ch.ty, Type::Char);
        assert_eq!(ch.init_int, 'A' as i64);
        let nf = mir.statics.iter().find(|s| s.name == "NOT_FALSE").unwrap();
        assert!(nf.init_bool);
    }

    #[test]
    #[should_panic(expected = "ICE: unevaluated initializer")]
    fn mir_panics_on_unevaluated_static_initializer() {
        let prog = Program {
            items: vec![Item::Static(StaticDef {
                visibility: Visibility::Private,
                mutable: false,
                name: "UNINIT".to_string(),
                ty: named_ty("i64"),
                init: make_expr(1, ExprKind::IntLit(1)),
                span: Default::default(),
            })],
        };
        let mut typed = check_program(&prog).expect("typeck should succeed");
        typed.statics.get_mut("UNINIT").unwrap().init_value = None;
        let _ = lower_program(&prog, &typed);
    }

    #[test]
    fn mir_canonicalizes_int_unary_not_to_bitnot_and_folds() {
        let make_fn = |name: &str, params: Vec<Param>, ret: &str, body_expr: Expr| {
            Item::Function(FnDef {
                attrs: vec![],
                visibility: Visibility::Private,
                is_unsafe: false,
                is_async: false,
                is_const: false,
                name: name.to_string(),
                generics: vec![],
                params,
                return_type: Some(named_ty(ret)),
                fails: vec![],
                needs: vec![],
                where_bounds: vec![],
                body: Block {
                    stmts: vec![Stmt {
                        kind: StmtKind::Return(Some(body_expr)),
                        span: Default::default(),
                    }],
                    tail_expr: None,
                    span: Default::default(),
                },
                span: Default::default(),
            })
        };

        let prog = Program {
            items: vec![
                make_fn(
                    "f_int",
                    vec![Param {
                        name: "x".to_string(),
                        mutable: false,
                        mode: ParamMode::Borrow,
                        ty: named_ty("i64"),
                        span: Default::default(),
                    }],
                    "i64",
                    make_expr(
                        2,
                        ExprKind::Unary {
                            op: UnaryOp::Not,
                            expr: Box::new(make_expr(1, ExprKind::Ident("x".to_string()))),
                        },
                    ),
                ),
                make_fn(
                    "f_bool",
                    vec![Param {
                        name: "b".to_string(),
                        mutable: false,
                        mode: ParamMode::Borrow,
                        ty: named_ty("bool"),
                        span: Default::default(),
                    }],
                    "bool",
                    make_expr(
                        4,
                        ExprKind::Unary {
                            op: UnaryOp::Not,
                            expr: Box::new(make_expr(3, ExprKind::Ident("b".to_string()))),
                        },
                    ),
                ),
                make_fn(
                    "f_const",
                    vec![],
                    "i64",
                    make_expr(
                        6,
                        ExprKind::Unary {
                            op: UnaryOp::Not,
                            expr: Box::new(make_expr(5, ExprKind::IntLit(4294967296))),
                        },
                    ),
                ),
            ],
        };

        let typed = check_program(&prog).expect("typeck should succeed");
        let mut mir = lower_program(&prog, &typed);

        let f_int = mir.functions.iter().find(|f| f.name == "f_int").unwrap();
        let has_bitnot = f_int.blocks.iter().any(|bb| {
            bb.stmts
                .iter()
                .any(|s| matches!(s, MirStmt::Assign(_, Rvalue::Unary(UnaryOp::BitNot, _))))
        });
        assert!(has_bitnot, "expected integer `!` to lower to UnaryOp::BitNot");

        let f_bool = mir.functions.iter().find(|f| f.name == "f_bool").unwrap();
        let has_not = f_bool.blocks.iter().any(|bb| {
            bb.stmts
                .iter()
                .any(|s| matches!(s, MirStmt::Assign(_, Rvalue::Unary(UnaryOp::Not, _))))
        });
        assert!(has_not, "expected bool `!` to remain UnaryOp::Not");

        optimize_mir(&mut mir);
        let f_const = mir.functions.iter().find(|f| f.name == "f_const").unwrap();
        let folded = f_const.blocks.iter().any(|bb| {
            matches!(
                &bb.terminator,
                Terminator::Return(Some(Operand::ConstInt(-4294967297, Type::I64)))
            ) || bb.stmts.iter().any(|s| {
                matches!(
                    s,
                    MirStmt::Assign(_, Rvalue::Use(Operand::ConstInt(-4294967297, Type::I64)))
                )
            })
        });
        assert!(
            folded,
            "expected constant integer `!4294967296` to fold to -4294967297 in MIR opt"
        );
    }

    #[test]
    fn mir_lowers_effect_specialized_async_functions_frames_awaits_and_spawn_scoped() {
        use ichor_typeck::check_program;

        let next_id = std::cell::Cell::new(1u32);
        let expr = |kind: ExprKind| -> Expr {
            let id = next_id.get();
            next_id.set(id + 1);
            Expr {
                module_id: ModuleId(0),
                id: LocalExprId(id),
                kind,
                span: Default::default(),
            }
        };
        let named_ty = |name: &str| TypeExpr {
            kind: TypeExprKind::Named(name.to_string()),
            span: Default::default(),
        };
        let empty_struct = |name: &str| {
            Item::Struct(StructDef {
                visibility: Visibility::Private,
                name: name.to_string(),
                generics: vec![],
                attrs: StructAttrs::default(),
                kind: StructKind::Named,
                fields: vec![],
                span: Default::default(),
            })
        };

        // effect Offset { fn delta() -> i64 }
        let eff_item = Item::Effect(EffectDef {
            visibility: Visibility::Private,
            name: "Offset".to_string(),
            generics: vec![],
            operations: vec![FnSigDef {
                attrs: vec![],
                visibility: Visibility::Private,
                is_unsafe: false,
                is_async: false,
                is_const: false,
                name: "delta".to_string(),
                generics: vec![],
                params: vec![],
                return_type: Some(named_ty("i64")),
                fails: vec![],
                needs: vec![],
                where_bounds: vec![],
                span: Default::default(),
            }],
            span: Default::default(),
        });

        let make_impl = |handler: &str, val: i64| {
            Item::Impl(ImplDef {
                is_unsafe: false,
                generics: vec![],
                trait_ref: Some(named_ty("Offset")),
                target_type: named_ty(handler),
                assoc_types: vec![],
                consts: vec![],
                methods: vec![FnDef {
                    attrs: vec![],
                    visibility: Visibility::Private,
                    is_unsafe: false,
                    is_async: false,
                    is_const: false,
                    name: "delta".to_string(),
                    generics: vec![],
                    params: vec![],
                    return_type: Some(named_ty("i64")),
                    fails: vec![],
                    needs: vec![],
                    where_bounds: vec![],
                    body: Block {
                        stmts: vec![],
                        tail_expr: Some(Box::new(expr(ExprKind::IntLit(val)))),
                        span: Default::default(),
                    },
                    span: Default::default(),
                }],
                span: Default::default(),
            })
        };

        // async fn leaf(x: i64) -> i64 needs Offset { x + Offset::delta() }
        let leaf_fn = Item::Function(FnDef {
            attrs: vec![],
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: true,
            is_const: false,
            name: "leaf".to_string(),
            generics: vec![],
            params: vec![Param {
                name: "x".to_string(),
                mutable: false,
                mode: ParamMode::Borrow,
                ty: named_ty("i64"),
                span: Default::default(),
            }],
            return_type: Some(named_ty("i64")),
            fails: vec![],
            needs: vec![vec!["Offset".to_string()]],
            where_bounds: vec![],
            body: Block {
                stmts: vec![],
                tail_expr: Some(Box::new(expr(ExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Box::new(expr(ExprKind::Ident("x".to_string()))),
                    rhs: Box::new(expr(ExprKind::PathCall {
                        path: vec!["Offset".to_string(), "delta".to_string()],
                        type_args: vec![],
                        args: vec![],
                    })),
                }))),
                span: Default::default(),
            },
            span: Default::default(),
        });

        // async fn outer(x: i64) -> i64 needs Offset { let f = leaf(x); await f }
        let outer_fn = Item::Function(FnDef {
            attrs: vec![],
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: true,
            is_const: false,
            name: "outer".to_string(),
            generics: vec![],
            params: vec![Param {
                name: "x".to_string(),
                mutable: false,
                mode: ParamMode::Borrow,
                ty: named_ty("i64"),
                span: Default::default(),
            }],
            return_type: Some(named_ty("i64")),
            fails: vec![],
            needs: vec![vec!["Offset".to_string()]],
            where_bounds: vec![],
            body: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Let {
                        name: "f".to_string(),
                        mutable: false,
                        ty: None,
                        init: expr(ExprKind::Call {
                            callee: "leaf".to_string(),
                            type_args: vec![],
                            args: vec![expr(ExprKind::Ident("x".to_string()))],
                        }),
                    },
                    span: Default::default(),
                }],
                tail_expr: Some(Box::new(expr(ExprKind::Await(Box::new(expr(
                    ExprKind::Ident("f".to_string()),
                )))))),
                span: Default::default(),
            },
            span: Default::default(),
        });

        // async fn worker(x: i64) needs Offset { let _ = Offset::delta(); }
        let worker_fn = Item::Function(FnDef {
            attrs: vec![],
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: true,
            is_const: false,
            name: "worker".to_string(),
            generics: vec![],
            params: vec![Param {
                name: "x".to_string(),
                mutable: false,
                mode: ParamMode::Borrow,
                ty: named_ty("i64"),
                span: Default::default(),
            }],
            return_type: None,
            fails: vec![],
            needs: vec![vec!["Offset".to_string()]],
            where_bounds: vec![],
            body: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Expr(expr(ExprKind::PathCall {
                        path: vec!["Offset".to_string(), "delta".to_string()],
                        type_args: vec![],
                        args: vec![],
                    })),
                    span: Default::default(),
                }],
                tail_expr: None,
                span: Default::default(),
            },
            span: Default::default(),
        });

        // fn main() -> i64 {
        //   let a = provide Offset = PlusTen {} { let f = outer(1); block_on(f) };
        //   let b = provide Offset = PlusTwenty {} {
        //     scope { spawn_scoped(worker, 2); }
        //     block_on(outer(3))
        //   };
        //   a + b
        // }
        let provide_a = expr(ExprKind::Provide {
            bindings: vec![(
                vec!["Offset".to_string()],
                expr(ExprKind::StructLit {
                    name: "PlusTen".to_string(),
                    type_args: vec![],
                    fields: vec![],
                }),
            )],
            body: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Let {
                        name: "f".to_string(),
                        mutable: false,
                        ty: None,
                        init: expr(ExprKind::Call {
                            callee: "outer".to_string(),
                            type_args: vec![],
                            args: vec![expr(ExprKind::IntLit(1))],
                        }),
                    },
                    span: Default::default(),
                }],
                tail_expr: Some(Box::new(expr(ExprKind::Call {
                    callee: "block_on".to_string(),
                    type_args: vec![],
                    args: vec![expr(ExprKind::Ident("f".to_string()))],
                }))),
                span: Default::default(),
            },
        });

        let provide_b = expr(ExprKind::Provide {
            bindings: vec![(
                vec!["Offset".to_string()],
                expr(ExprKind::StructLit {
                    name: "PlusTwenty".to_string(),
                    type_args: vec![],
                    fields: vec![],
                }),
            )],
            body: Block {
                stmts: vec![Stmt {
                    kind: StmtKind::Scope {
                        body: Block {
                            stmts: vec![Stmt {
                                kind: StmtKind::Expr(expr(ExprKind::Call {
                                    callee: "spawn_scoped".to_string(),
                                    type_args: vec![],
                                    args: vec![
                                        expr(ExprKind::Ident("worker".to_string())),
                                        expr(ExprKind::IntLit(2)),
                                    ],
                                })),
                                span: Default::default(),
                            }],
                            tail_expr: None,
                            span: Default::default(),
                        },
                    },
                    span: Default::default(),
                }],
                tail_expr: Some(Box::new(expr(ExprKind::Call {
                    callee: "block_on".to_string(),
                    type_args: vec![],
                    args: vec![expr(ExprKind::Call {
                        callee: "outer".to_string(),
                        type_args: vec![],
                        args: vec![expr(ExprKind::IntLit(3))],
                    })],
                }))),
                span: Default::default(),
            },
        });

        let main_fn = Item::Function(FnDef {
            attrs: vec![],
            visibility: Visibility::Private,
            is_unsafe: false,
            is_async: false,
            is_const: false,
            name: "main".to_string(),
            generics: vec![],
            params: vec![],
            return_type: Some(named_ty("i64")),
            fails: vec![],
            needs: vec![],
            where_bounds: vec![],
            body: Block {
                stmts: vec![
                    Stmt {
                        kind: StmtKind::Let {
                            name: "a".to_string(),
                            mutable: false,
                            ty: Some(named_ty("i64")),
                            init: provide_a,
                        },
                        span: Default::default(),
                    },
                    Stmt {
                        kind: StmtKind::Let {
                            name: "b".to_string(),
                            mutable: false,
                            ty: Some(named_ty("i64")),
                            init: provide_b,
                        },
                        span: Default::default(),
                    },
                ],
                tail_expr: Some(Box::new(expr(ExprKind::Binary {
                    op: BinaryOp::Add,
                    lhs: Box::new(expr(ExprKind::Ident("a".to_string()))),
                    rhs: Box::new(expr(ExprKind::Ident("b".to_string()))),
                }))),
                span: Default::default(),
            },
            span: Default::default(),
        });

        let impl_ten = make_impl("PlusTen", 10);
        let impl_twenty = make_impl("PlusTwenty", 20);

        let prog = Program {
            items: vec![
                eff_item,
                empty_struct("PlusTen"),
                empty_struct("PlusTwenty"),
                impl_ten,
                impl_twenty,
                leaf_fn,
                outer_fn,
                worker_fn,
                main_fn,
            ],
        };

        let typed = check_program(&prog).expect("typeck should succeed");
        let mir = lower_program(&prog, &typed);

        let expected_specs = [
            "leaf__eff__Offset_PlusTen",
            "leaf__eff__Offset_PlusTwenty",
            "outer__eff__Offset_PlusTen",
            "outer__eff__Offset_PlusTwenty",
            "worker__eff__Offset_PlusTwenty",
        ];

        for spec in expected_specs {
            let frame_name = format!("__AsyncFrame_{}", spec);
            assert!(
                mir.structs.iter().any(|s| s.name == frame_name),
                "missing specialized frame struct {}",
                frame_name
            );
            let ctor = mir
                .functions
                .iter()
                .find(|f| f.name == spec)
                .unwrap_or_else(|| panic!("missing specialized constructor {}", spec));
            assert_eq!(ctor.return_type, Type::Struct(frame_name.clone()));
            let poll_name = format!("__poll_{}", spec);
            assert!(
                mir.functions.iter().any(|f| f.name == poll_name),
                "missing specialized poll fn {}",
                poll_name
            );
        }

        // Unspecialized synthetic frames must not remain
        for orig in ["leaf", "outer", "worker"] {
            let unspec_frame = format!("__AsyncFrame_{}", orig);
            assert!(
                !mir.structs.iter().any(|s| s.name == unspec_frame),
                "unspecialized synthetic frame {} should be removed",
                unspec_frame
            );
        }

        // Nested await inside __poll_outer__eff__Offset_PlusTen must poll __poll_leaf__eff__Offset_PlusTen
        // and extract __result from __AsyncFrame_leaf__eff__Offset_PlusTen
        let poll_outer_ten = mir
            .functions
            .iter()
            .find(|f| f.name == "__poll_outer__eff__Offset_PlusTen")
            .expect("poll outer PlusTen");
        let calls_specialized_sub_poll = poll_outer_ten.blocks.iter().any(|bb| {
            bb.stmts.iter().any(|s| {
                matches!(
                    s,
                    MirStmt::Call { callee, .. } if callee == "__poll_leaf__eff__Offset_PlusTen"
                )
            })
        });
        assert!(
            calls_specialized_sub_poll,
            "expected __poll_outer__eff__Offset_PlusTen to call __poll_leaf__eff__Offset_PlusTen"
        );
        let reads_specialized_sub_result = poll_outer_ten.blocks.iter().any(|bb| {
            bb.stmts.iter().any(|s| {
                matches!(
                    s,
                    MirStmt::Assign(
                        _,
                        Rvalue::Use(Operand::Copy(Place::Field {
                            struct_name,
                            field,
                            ..
                        }))
                    ) if struct_name == "__AsyncFrame_leaf__eff__Offset_PlusTen" && field == "__result"
                )
            })
        });
        assert!(
            reads_specialized_sub_result,
            "expected __poll_outer__eff__Offset_PlusTen to read __result from specialized sub-frame"
        );

        // main must use specialized __ichor_fn_addr___poll_* and sync_scope_spawn_async::*
        let main_mir = mir.functions.iter().find(|f| f.name == "main").unwrap();
        let main_callees: Vec<&str> = main_mir
            .blocks
            .iter()
            .flat_map(|bb| bb.stmts.iter())
            .filter_map(|s| match s {
                MirStmt::Call { callee, .. } => Some(callee.as_str()),
                _ => None,
            })
            .collect();
        assert!(
            main_callees.contains(&"__ichor_fn_addr___poll_outer__eff__Offset_PlusTen"),
            "expected specialized block_on poll addr for PlusTen, got {:?}",
            main_callees
        );
        assert!(
            main_callees.contains(&"__ichor_fn_addr___poll_outer__eff__Offset_PlusTwenty"),
            "expected specialized block_on poll addr for PlusTwenty, got {:?}",
            main_callees
        );
        assert!(
            main_callees.contains(&"sync_scope_spawn_async::worker__eff__Offset_PlusTwenty"),
            "expected specialized sync_scope_spawn_async for worker, got {:?}",
            main_callees
        );
    }
}
