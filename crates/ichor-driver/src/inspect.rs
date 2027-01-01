use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use ichor_ast::{
    ConstDef, EffectDef, EnumDef, ExternFnDecl, FieldDef, FnDef, FnSigDef, GenericParam, ImplDef,
    Item, ModDef, ModuleId, Program, ReprKind, StaticDef, StructDef, TraitDef, TraitImplDef,
    TypeAliasDef, TypeExpr, TypeExprKind, VariantKind,
};
use ichor_manifest::{active_toolchain_version, MANIFEST_FILENAME};
use ichor_span::{span_to_source_pos, suggest_near_names, SourcePos, Span};
use ichor_typeck::{Type, TypedProgram};

use crate::guide::json_escape;
use crate::{
    inject_builtin_prelude, is_ichor_source_path, load_source_file, resolve_import_path_flexible,
    resolve_mod_path,
};

/// Kind of a compiler-resolved symbol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Function,
    ExternFn,
    Struct,
    Field,
    Static,
    Const,
    Mod,
    TypeAlias,
    Enum,
    Trait,
    Impl,
    TraitImpl,
    Effect,
    Builtin,
}

impl SymbolKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Function => "fn",
            Self::ExternFn => "extern_fn",
            Self::Struct => "struct",
            Self::Field => "field",
            Self::Static => "static",
            Self::Const => "const",
            Self::Mod => "mod",
            Self::TypeAlias => "type",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Impl => "impl",
            Self::TraitImpl => "impl",
            Self::Effect => "effect",
            Self::Builtin => "builtin",
        }
    }
}

/// Source span coordinates for a symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolSpanInfo {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
}

impl From<SourcePos> for SymbolSpanInfo {
    fn from(pos: SourcePos) -> Self {
        Self {
            start_byte: pos.start_byte,
            end_byte: pos.end_byte,
            start_line: pos.start_line,
            start_col: pos.start_col,
            end_line: pos.end_line,
            end_col: pos.end_col,
        }
    }
}

/// A single compiler-resolved symbol entry.
#[derive(Debug, Clone)]
pub struct SymbolInfo {
    pub name: String,
    pub qualified_name: String,
    pub module: String,
    pub kind: SymbolKind,
    pub signature: String,
    pub docs: Option<String>,
    pub file: String,
    pub span: Option<SymbolSpanInfo>,
    pub source: Option<String>,
    pub is_std: bool,
}

/// A mapped `.ichor` module with its imports and exported items.
#[derive(Debug, Clone)]
pub struct ModuleMapEntry {
    pub module: String,
    pub path: String,
    pub imports: Vec<String>,
    pub items: Vec<SymbolInfo>,
}

/// Result of `ichor map`.
#[derive(Debug, Clone)]
pub struct MapReport {
    pub version: String,
    pub root: String,
    pub modules: Vec<ModuleMapEntry>,
}

/// Result of `ichor show`.
#[derive(Debug, Clone)]
pub struct ShowReport {
    pub version: String,
    pub query: String,
    pub matches: Vec<SymbolInfo>,
}

/// Built-in compiler intrinsics with canonical signatures and documentation.
const BUILTIN_SYMBOLS: &[(&str, &str, &str)] = &[
    (
        "print_i64",
        "fn print_i64(value: i64)",
        "Prints a 64-bit signed integer to stdout without a trailing newline.",
    ),
    (
        "println_i64",
        "fn println_i64(value: i64)",
        "Prints a 64-bit signed integer to stdout followed by a newline.",
    ),
    (
        "print_f64",
        "fn print_f64(value: f64)",
        "Prints a 64-bit floating-point number to stdout without a trailing newline.",
    ),
    (
        "println_f64",
        "fn println_f64(value: f64)",
        "Prints a 64-bit floating-point number to stdout followed by a newline.",
    ),
    (
        "print_bool",
        "fn print_bool(value: bool)",
        "Prints a boolean value to stdout without a trailing newline.",
    ),
    (
        "println_bool",
        "fn println_bool(value: bool)",
        "Prints a boolean value to stdout followed by a newline.",
    ),
    (
        "box_new",
        "fn box_new<T>(value: T) -> Box<T>",
        "Allocates `value` on the heap with deterministic RAII drop.",
    ),
    (
        "assert",
        "fn assert(cond: bool)",
        "Aborts execution with a non-zero exit code if `cond` is false.",
    ),
    (
        "abs_i64",
        "fn abs_i64(value: i64) -> i64",
        "Returns the absolute value of a 64-bit signed integer.",
    ),
    (
        "min_i64",
        "fn min_i64(a: i64, b: i64) -> i64",
        "Returns the smaller of two 64-bit signed integers.",
    ),
    (
        "max_i64",
        "fn max_i64(a: i64, b: i64) -> i64",
        "Returns the larger of two 64-bit signed integers.",
    ),
    (
        "sqrt_f64",
        "fn sqrt_f64(value: f64) -> f64",
        "Returns the square root of a 64-bit floating-point number.",
    ),
    (
        "simd_splat",
        "fn simd_splat<T, N>(value: T) -> Simd<T, N>",
        "Broadcasts a scalar value across all lanes of a SIMD vector.",
    ),
    (
        "simd_fma",
        "fn simd_fma<T, N>(a: Simd<T, N>, b: Simd<T, N>, c: Simd<T, N>) -> Simd<T, N>",
        "Computes fused multiply-add `a * b + c` across all SIMD lanes.",
    ),
    (
        "simd_reduce_add",
        "fn simd_reduce_add<T, N>(v: Simd<T, N>) -> T",
        "Sums all lanes of a SIMD vector into a scalar.",
    ),
    (
        "mem_alloc",
        "fn mem_alloc(size: i64, align: i64) -> u64",
        "Allocates raw heap memory with the given byte size and alignment.",
    ),
    (
        "mem_realloc",
        "fn mem_realloc(ptr: u64, old_size: i64, new_size: i64, align: i64) -> u64",
        "Reallocates raw heap memory to a new byte size.",
    ),
    (
        "mem_dealloc",
        "fn mem_dealloc(ptr: u64, size: i64, align: i64)",
        "Deallocates raw heap memory previously allocated by `mem_alloc`.",
    ),
];

fn format_type_expr(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Named(s) => s.clone(),
        TypeExprKind::Unit => "()".to_string(),
        TypeExprKind::Ref {
            mutable: false,
            inner,
        } => format!("&{}", format_type_expr(inner)),
        TypeExprKind::Ref {
            mutable: true,
            inner,
        } => format!("&mut {}", format_type_expr(inner)),
        TypeExprKind::RawPtr {
            mutable: false,
            inner,
        } => format!("*const {}", format_type_expr(inner)),
        TypeExprKind::RawPtr {
            mutable: true,
            inner,
        } => format!("*mut {}", format_type_expr(inner)),
        TypeExprKind::Box(inner) => format!("Box<{}>", format_type_expr(inner)),
        TypeExprKind::Array { elem, len } => format!("[{}; {}]", format_type_expr(elem), len),
        TypeExprKind::Simd { elem, lanes } => {
            format!("Simd<{}, {}>", format_type_expr(elem), lanes)
        }
        TypeExprKind::Path(segs) => segs.join("::"),
        TypeExprKind::Generic { name, args } => {
            let arg_strs: Vec<String> = args
                .iter()
                .map(|a| match a {
                    ichor_ast::TypeArg::Type(t) => format_type_expr(t),
                    ichor_ast::TypeArg::ConstInt(n) => n.to_string(),
                })
                .collect();
            format!("{}<{}>", name, arg_strs.join(", "))
        }
        TypeExprKind::Tuple(elems) => {
            let elem_strs: Vec<String> = elems.iter().map(format_type_expr).collect();
            format!("({})", elem_strs.join(", "))
        }
        TypeExprKind::Slice(inner) => format!("[{}]", format_type_expr(inner)),
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => {
            let pstrs: Vec<String> = params.iter().map(format_type_expr).collect();
            let prefix = if *is_unsafe { "unsafe " } else { "" };
            match ret {
                Some(r) => format!("{}fn({}) -> {}", prefix, pstrs.join(", "), format_type_expr(r)),
                None => format!("{}fn({})", prefix, pstrs.join(", ")),
            }
        }
        TypeExprKind::Error => "<error>".to_string(),
    }
}

fn format_generics(generics: &[GenericParam]) -> String {
    if generics.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = generics
        .iter()
        .map(|g| match g {
            GenericParam::Type { name, bounds, .. } => {
                if bounds.is_empty() {
                    name.clone()
                } else {
                    let bstrs: Vec<String> = bounds.iter().map(|b| b.join("::")).collect();
                    format!("{}: {}", name, bstrs.join(" + "))
                }
            }
            GenericParam::Const { name, ty, .. } => {
                format!("const {}: {}", name, format_type_expr(ty))
            }
        })
        .collect();
    format!("<{}>", parts.join(", "))
}

fn format_fn_sig_def(sig: &FnSigDef, resolved: Option<&ichor_typeck::FnSig>) -> String {
    let mut prefix = String::new();
    if sig.is_const {
        prefix.push_str("const ");
    }
    if sig.is_unsafe {
        prefix.push_str("unsafe ");
    }
    if sig.is_async {
        prefix.push_str("async ");
    }
    let gen = format_generics(&sig.generics);
    let params: Vec<String> = sig
        .params
        .iter()
        .enumerate()
        .map(|(idx, p)| {
            let ty_str = resolved
                .and_then(|r| r.params.get(idx))
                .filter(|(_, _, t)| !t.is_error())
                .map(|(_, _, t)| t.to_string())
                .unwrap_or_else(|| format_type_expr(&p.ty));
            if p.mutable {
                format!("mut {}: {}", p.name, ty_str)
            } else {
                format!("{}: {}", p.name, ty_str)
            }
        })
        .collect();
    let ret_str = resolved
        .map(|r| &r.return_type)
        .filter(|t| !t.is_error())
        .map(|t| {
            if *t == Type::Unit {
                None
            } else {
                Some(t.to_string())
            }
        })
        .unwrap_or_else(|| sig.return_type.as_ref().map(format_type_expr));

    match ret_str {
        Some(rt) => format!("{}fn {}{}({}) -> {}", prefix, sig.name, gen, params.join(", "), rt),
        None => format!("{}fn {}{}({})", prefix, sig.name, gen, params.join(", ")),
    }
}

fn format_fn_signature(f: &FnDef, typed: &TypedProgram) -> String {
    let mut prefix = String::new();
    if f.is_unsafe {
        prefix.push_str("unsafe ");
    }
    if f.is_async {
        prefix.push_str("async ");
    }
    let gen = format_generics(&f.generics);
    if let Some(sig) = typed.functions.get(&f.name) {
        let params: Vec<String> = sig
            .params
            .iter()
            .enumerate()
            .map(|(idx, (n, m, t))| {
                let ty_str = if !t.is_error() {
                    t.to_string()
                } else {
                    f.params
                        .get(idx)
                        .map(|p| format_type_expr(&p.ty))
                        .unwrap_or_else(|| t.to_string())
                };
                if *m {
                    format!("mut {}: {}", n, ty_str)
                } else {
                    format!("{}: {}", n, ty_str)
                }
            })
            .collect();
        let ret_str = if !sig.return_type.is_error() {
            if sig.return_type == Type::Unit {
                None
            } else {
                Some(sig.return_type.to_string())
            }
        } else {
            f.return_type.as_ref().map(format_type_expr)
        };
        match ret_str {
            None => format!("{}fn {}{}({})", prefix, sig.name, gen, params.join(", ")),
            Some(rt) => format!(
                "{}fn {}{}({}) -> {}",
                prefix,
                sig.name,
                gen,
                params.join(", "),
                rt
            ),
        }
    } else {
        let params: Vec<String> = f
            .params
            .iter()
            .map(|p| {
                if p.mutable {
                    format!("mut {}: {}", p.name, format_type_expr(&p.ty))
                } else {
                    format!("{}: {}", p.name, format_type_expr(&p.ty))
                }
            })
            .collect();
        match &f.return_type {
            Some(rt) => format!(
                "{}fn {}{}({}) -> {}",
                prefix,
                f.name,
                gen,
                params.join(", "),
                format_type_expr(rt)
            ),
            None => format!("{}fn {}{}({})", prefix, f.name, gen, params.join(", ")),
        }
    }
}

fn format_extern_fn_signature(ef: &ExternFnDecl) -> String {
    let params: Vec<String> = ef
        .params
        .iter()
        .map(|p| {
            if p.mutable {
                format!("mut {}: {}", p.name, format_type_expr(&p.ty))
            } else {
                format!("{}: {}", p.name, format_type_expr(&p.ty))
            }
        })
        .collect();
    match &ef.return_type {
        Some(rt) => format!(
            "extern \"{}\" fn {}({}) -> {}",
            ef.abi,
            ef.name,
            params.join(", "),
            format_type_expr(rt)
        ),
        None => format!("extern \"{}\" fn {}({})", ef.abi, ef.name, params.join(", ")),
    }
}

fn format_struct_signature(s: &StructDef, typed: &TypedProgram) -> String {
    let mut attrs = Vec::new();
    match s.attrs.repr {
        ReprKind::Ichor => {}
        ReprKind::C => attrs.push("@repr(C)".to_string()),
        ReprKind::Packed => attrs.push("@repr(packed)".to_string()),
    }
    if let Some(a) = s.attrs.align {
        attrs.push(format!("@align({})", a));
    }
    if s.attrs.layout_soa {
        attrs.push("@layout(SoA)".to_string());
    }
    let attr_prefix = if attrs.is_empty() {
        String::new()
    } else {
        format!("{} ", attrs.join(" "))
    };
    let fields: Vec<String> = s
        .fields
        .iter()
        .map(|f| {
            let ty_str = typed
                .structs
                .get(&s.name)
                .and_then(|si| si.fields.iter().find(|(n, _)| n == &f.name))
                .map(|(_, t)| t.to_string())
                .unwrap_or_else(|| format_type_expr(&f.ty));
            format!("{}: {}", f.name, ty_str)
        })
        .collect();
    if fields.is_empty() {
        format!("{}struct {} {{}}", attr_prefix, s.name)
    } else {
        format!("{}struct {} {{ {} }}", attr_prefix, s.name, fields.join(", "))
    }
}

fn format_field_signature(struct_name: &str, f: &FieldDef, typed: &TypedProgram) -> String {
    let ty_str = typed
        .structs
        .get(struct_name)
        .and_then(|si| si.fields.iter().find(|(n, _)| n == &f.name))
        .map(|(_, t)| t.to_string())
        .unwrap_or_else(|| format_type_expr(&f.ty));
    format!("{}.{}: {}", struct_name, f.name, ty_str)
}

fn format_static_signature(st: &StaticDef, typed: &TypedProgram) -> String {
    let ty_str = typed
        .statics
        .get(&st.name)
        .map(|info| info.ty.to_string())
        .unwrap_or_else(|| format_type_expr(&st.ty));
    if st.mutable {
        format!("static mut {}: {}", st.name, ty_str)
    } else {
        format!("static {}: {}", st.name, ty_str)
    }
}

fn format_trait_impl_signature(ti: &TraitImplDef) -> String {
    let unsafe_kw = if ti.is_unsafe { "unsafe " } else { "" };
    let neg = if ti.is_negative { "!" } else { "" };
    format!("{}impl {}{} for {}", unsafe_kw, neg, ti.trait_kind, ti.target_type)
}

fn format_const_signature(c: &ConstDef, typed: &TypedProgram) -> String {
    let ty_str = typed
        .statics
        .get(&c.name)
        .filter(|info| !info.ty.is_error())
        .map(|info| info.ty.to_string())
        .unwrap_or_else(|| format_type_expr(&c.ty));
    format!("const {}: {}", c.name, ty_str)
}

fn format_mod_signature(m: &ModDef) -> String {
    format!("mod {}", m.name)
}

fn format_type_alias_signature(ta: &TypeAliasDef) -> String {
    let gen = format_generics(&ta.generics);
    format!("type {}{} = {}", ta.name, gen, format_type_expr(&ta.ty))
}

fn format_enum_signature(e: &EnumDef, typed: &TypedProgram) -> String {
    let gen = format_generics(&e.generics);
    let enum_info = typed.enums.get(&e.name);
    let variants: Vec<String> = e
        .variants
        .iter()
        .map(|v| {
            let resolved_v = enum_info.and_then(|ei| ei.variants.iter().find(|rv| rv.name == v.name));
            match &v.kind {
                VariantKind::Unit => v.name.clone(),
                VariantKind::Tuple(tys) => {
                    let fields: Vec<String> = tys
                        .iter()
                        .enumerate()
                        .map(|(idx, ty)| {
                            resolved_v
                                .and_then(|rv| rv.tuple_fields.get(idx))
                                .filter(|t| !t.is_error())
                                .map(|t| t.to_string())
                                .unwrap_or_else(|| format_type_expr(ty))
                        })
                        .collect();
                    format!("{}({})", v.name, fields.join(", "))
                }
                VariantKind::Struct(sfields) => {
                    let fields: Vec<String> = sfields
                        .iter()
                        .map(|f| {
                            let ty_str = resolved_v
                                .and_then(|rv| rv.struct_fields.iter().find(|(n, _)| n == &f.name))
                                .filter(|(_, t)| !t.is_error())
                                .map(|(_, t)| t.to_string())
                                .unwrap_or_else(|| format_type_expr(&f.ty));
                            format!("{}: {}", f.name, ty_str)
                        })
                        .collect();
                    format!("{} {{ {} }}", v.name, fields.join(", "))
                }
            }
        })
        .collect();
    if variants.is_empty() {
        format!("enum {}{} {{}}", e.name, gen)
    } else {
        format!("enum {}{} {{ {} }}", e.name, gen, variants.join(", "))
    }
}

fn format_trait_signature(tr: &TraitDef) -> String {
    let gen = format_generics(&tr.generics);
    let super_str = if tr.supertraits.is_empty() {
        String::new()
    } else {
        let s: Vec<String> = tr.supertraits.iter().map(|p| p.join("::")).collect();
        format!(": {}", s.join(" + "))
    };
    let mut members: Vec<String> = Vec::new();
    for at in &tr.assoc_types {
        members.push(format!("type {}", at));
    }
    for m in &tr.methods {
        members.push(format_fn_sig_def(&m.sig, None));
    }
    if members.is_empty() {
        format!("trait {}{}{} {{}}", tr.name, gen, super_str)
    } else {
        format!("trait {}{}{} {{ {} }}", tr.name, gen, super_str, members.join("; "))
    }
}

fn format_impl_signature(imp: &ImplDef) -> String {
    let unsafe_kw = if imp.is_unsafe { "unsafe " } else { "" };
    let gen = format_generics(&imp.generics);
    let target = format_type_expr(&imp.target_type);
    match &imp.trait_ref {
        Some(tr) => format!("{}impl{} {} for {}", unsafe_kw, gen, format_type_expr(tr), target),
        None => format!("{}impl{} {}", unsafe_kw, gen, target),
    }
}

fn format_effect_signature(ef: &EffectDef, typed: &TypedProgram) -> String {
    let gen = format_generics(&ef.generics);
    let ef_info = typed.effects.get(&ef.name);
    let ops: Vec<String> = ef
        .operations
        .iter()
        .map(|op| {
            let resolved = ef_info.and_then(|ei| ei.operations.get(&op.name));
            format_fn_sig_def(op, resolved)
        })
        .collect();
    if ops.is_empty() {
        format!("effect {}{} {{}}", ef.name, gen)
    } else {
        format!("effect {}{} {{ {} }}", ef.name, gen, ops.join("; "))
    }
}

/// Extracts leading doc comments (`///` or contiguous `//` lines immediately preceding `span.start`).
/// Walks backward over attribute lines (`#[...]` / `@...`) if `span.start` starts at the keyword.
pub fn extract_leading_doc_comment(source: &str, span: Span) -> Option<String> {
    let start = span.start.min(source.len());
    let prefix = &source[..start];

    // Find the start of the line containing `span.start`.
    let line_start = prefix.rfind('\n').map(|idx| idx + 1).unwrap_or(0);
    let before_line = &source[..line_start];
    if before_line.is_empty() {
        return None;
    }

    let lines: Vec<&str> = before_line.lines().collect();
    let mut idx = lines.len();

    // Skip attribute lines immediately attached to the declaration.
    while idx > 0 {
        let trimmed = lines[idx - 1].trim();
        if trimmed.starts_with("#[") || trimmed.starts_with('@') {
            idx -= 1;
        } else {
            break;
        }
    }

    // Collect contiguous comment lines directly above.
    let mut raw_comments: Vec<&str> = Vec::new();
    let mut saw_triple_slash = false;
    while idx > 0 {
        let trimmed = lines[idx - 1].trim();
        if let Some(rest) = trimmed.strip_prefix("///") {
            saw_triple_slash = true;
            raw_comments.push(rest.strip_prefix(' ').unwrap_or(rest));
            idx -= 1;
        } else if !saw_triple_slash {
            if let Some(rest) = trimmed.strip_prefix("//") {
                raw_comments.push(rest.strip_prefix(' ').unwrap_or(rest));
                idx -= 1;
            } else {
                break;
            }
        } else {
            break;
        }
    }

    if raw_comments.is_empty() {
        return None;
    }
    raw_comments.reverse();
    let doc = raw_comments.join("\n").trim().to_string();
    if doc.is_empty() {
        None
    } else {
        Some(doc)
    }
}

fn slice_source(source: &str, span: Span) -> Option<String> {
    if span.end <= span.start || span.start >= source.len() {
        return None;
    }
    let end = span.end.min(source.len());
    let mut s = span.start;
    while s > 0 && !source.is_char_boundary(s) {
        s -= 1;
    }
    let mut e = end;
    while e < source.len() && !source.is_char_boundary(e) {
        e += 1;
    }
    Some(source[s..e].trim().to_string())
}

/// Derives a canonical module path like `src::lib` or `std::collections::vec` from a file path.
fn module_name_for_file(file: &Path, root: &Path, is_std: bool) -> String {
    let rel = file.strip_prefix(root).unwrap_or(file);
    let mut parts: Vec<String> = Vec::new();
    if is_std {
        parts.push("std".to_string());
    }
    for comp in rel.components() {
        if let std::path::Component::Normal(os) = comp {
            if let Some(s) = os.to_str() {
                parts.push(s.to_string());
            }
        }
    }
    if let Some(last) = parts.last_mut() {
        if let Some(stem) = last.strip_suffix(".ichor") {
            *last = stem.to_string();
        }
    }
    if parts.len() > 1 && parts.last().map(|s| s.as_str()) == Some("mod") {
        parts.pop();
    }
    if parts.is_empty() {
        file.file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("main")
            .to_string()
    } else {
        parts.join("::")
    }
}

/// Discovers `.ichor` files under `root`, skipping build artifacts and hidden directories.
fn discover_project_ichor_files(root: &Path, skip_tests: bool) -> Result<Vec<PathBuf>, String> {
    if root.is_file() {
        if !is_ichor_source_path(root) {
            return Err(format!(
                "invalid source file `{}`: expected a `.ichor` file",
                root.display()
            ));
        }
        return Ok(vec![root.to_path_buf()]);
    }
    let mut files = Vec::new();
    fn walk(dir: &Path, skip_tests: bool, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("failed to read directory `{}`: {}", dir.display(), e))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| format!("failed to read entry in `{}`: {}", dir.display(), e))?;
            let path = entry.path();
            if path.is_dir() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if matches!(
                    name,
                    "target" | ".git" | ".ichor-cache" | "node_modules" | "fuzz"
                ) || name.starts_with('.')
                {
                    continue;
                }
                walk(&path, skip_tests, out)?;
            } else if is_ichor_source_path(&path) {
                if skip_tests {
                    let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if fname.ends_with("_test.ichor") || fname.ends_with("_bench.ichor") {
                        continue;
                    }
                }
                out.push(path);
            }
        }
        Ok(())
    }
    walk(root, skip_tests, &mut files)?;
    files.sort();
    Ok(files)
}

/// Locates the canonical trusted Ichor `std/` root strictly from `ICHOR_STD_PATH`,
/// executable-relative toolchain directories, or the compile-time `std/` root.
///
/// Unlike `locate_std_dir`, this NEVER searches local parent directories or `current_dir`,
/// preventing untrusted packages from spoofing `std::` modules.
pub fn locate_trusted_std_dir() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("ICHOR_STD_PATH") {
        if !env_path.is_empty() {
            let p = PathBuf::from(env_path);
            let candidate = if p.join("std").is_dir() {
                p.join("std")
            } else {
                p
            };
            if candidate.is_dir() {
                if let Ok(canon) = std::fs::canonicalize(&candidate) {
                    return Some(canon);
                }
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        while let Some(d) = cur {
            let cand = d.join("std");
            if cand.is_dir() && cand.join("simd.ichor").is_file() {
                if let Ok(canon) = std::fs::canonicalize(&cand) {
                    return Some(canon);
                }
            }
            cur = d.parent();
        }
    }
    let compile_time_std = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("std");
    if compile_time_std.is_dir() {
        if let Ok(canon) = std::fs::canonicalize(&compile_time_std) {
            return Some(canon);
        }
    }
    None
}

/// Attempts to locate the Ichor `std/` directory from `ICHOR_STD_PATH`, ancestor directories,
/// the executable's location, or the build-time workspace root.
pub fn locate_std_dir(search_from: Option<&Path>) -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("ICHOR_STD_PATH") {
        let p = PathBuf::from(env_path);
        if p.join("std").is_dir() {
            return Some(p.join("std"));
        }
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Some(start) = search_from {
        let mut cur = if start.is_file() {
            start.parent()
        } else {
            Some(start)
        };
        while let Some(d) = cur {
            let cand = d.join("std");
            if cand.is_dir() && cand.join("simd.ichor").is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut cur = Some(cwd.as_path());
        while let Some(d) = cur {
            let cand = d.join("std");
            if cand.is_dir() && cand.join("simd.ichor").is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        while let Some(d) = cur {
            let cand = d.join("std");
            if cand.is_dir() && cand.join("simd.ichor").is_file() {
                return Some(cand);
            }
            cur = d.parent();
        }
    }
    let compile_time_std = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("std");
    if compile_time_std.is_dir() {
        return Some(compile_time_std);
    }
    None
}

/// Caches lexed and parsed `.ichor` modules across inspection queries to avoid
/// reparsing shared transitive imports (such as `std::*`).
#[derive(Default)]
struct InspectModuleCache {
    parsed: HashMap<PathBuf, (String, Program)>,
    next_module_id: u32,
}

impl InspectModuleCache {
    fn load_parsed(&mut self, file_path: &Path) -> Result<(PathBuf, String, Program), String> {
        let canonical =
            std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        if let Some((src, prog)) = self.parsed.get(&canonical) {
            return Ok((canonical, src.clone(), prog.clone()));
        }
        let source = load_source_file(file_path)?;
        let (tokens, _lex_errs) = ichor_lexer::lex_lossy(&source);
        let mod_id = ModuleId(self.next_module_id);
        self.next_module_id = self.next_module_id.wrapping_add(1);
        let (program, _parse_errs) = ichor_parser::parse_lossy_with_module_id(&tokens, mod_id);
        self.parsed
            .insert(canonical.clone(), (source.clone(), program.clone()));
        Ok((canonical, source, program))
    }
}

/// Loads `entry_path` and all transitively reachable `import` / `mod` targets into a
/// merged `Program` for cross-module typechecking.
///
/// - Uses the compiler's shared `resolve_import_path_flexible` and `resolve_mod_path`.
/// - Prevents infinite recursion on cyclic module graphs via `active_stack` and `visited`.
/// - Falls back to partial inspection if any imported or `mod`-referenced file is missing
///   or unreadable.
fn load_program_for_inspect(
    entry_path: &Path,
    cache: &mut InspectModuleCache,
) -> Result<(String, Program, Program), String> {
    let (entry_canon, entry_source, entry_program) = cache.load_parsed(entry_path)?;
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut active_stack: HashSet<PathBuf> = HashSet::new();
    let mut merged_items: Vec<Item> = Vec::new();

    fn visit(
        file_path: &Path,
        cache: &mut InspectModuleCache,
        visited: &mut HashSet<PathBuf>,
        active_stack: &mut HashSet<PathBuf>,
        merged_items: &mut Vec<Item>,
    ) {
        let Ok((canonical, _src, prog)) = cache.load_parsed(file_path) else {
            return;
        };
        if visited.contains(&canonical) || active_stack.contains(&canonical) {
            return;
        }
        active_stack.insert(canonical.clone());

        let mut own_items = Vec::new();
        for item in prog.items {
            match item {
                Item::Import(imp) => {
                    if let Ok(target) =
                        resolve_import_path_flexible(file_path, &imp.path, imp.span, None)
                    {
                        visit(&target, cache, visited, active_stack, merged_items);
                    }
                }
                Item::Mod(m) => {
                    if let Some(inline_items) = m.items {
                        own_items.extend(inline_items);
                    } else if let Ok(target) = resolve_mod_path(file_path, &m.name, m.span) {
                        visit(&target, cache, visited, active_stack, merged_items);
                    }
                }
                other => own_items.push(other),
            }
        }
        merged_items.extend(own_items);
        active_stack.remove(&canonical);
        visited.insert(canonical);
    }

    // Visit entry's dependencies first, then append entry's own items.
    active_stack.insert(entry_canon.clone());
    let mut entry_own_items = Vec::new();
    for item in &entry_program.items {
        match item {
            Item::Import(imp) => {
                if let Ok(target) =
                    resolve_import_path_flexible(entry_path, &imp.path, imp.span, None)
                {
                    visit(&target, cache, &mut visited, &mut active_stack, &mut merged_items);
                }
            }
            Item::Mod(m) => {
                if let Some(ref inline_items) = m.items {
                    entry_own_items.extend(inline_items.clone());
                } else if let Ok(target) = resolve_mod_path(entry_path, &m.name, m.span) {
                    visit(&target, cache, &mut visited, &mut active_stack, &mut merged_items);
                }
            }
            other => entry_own_items.push(other.clone()),
        }
    }
    merged_items.extend(entry_own_items);
    active_stack.remove(&entry_canon);
    visited.insert(entry_canon);

    let mut merged_program = Program {
        items: merged_items,
    };
    inject_builtin_prelude(&mut merged_program, None);
    Ok((entry_source, entry_program, merged_program))
}

/// Parses and typechecks a single `.ichor` file using the compiler frontend (with
/// transitive import/mod resolution), extracting all exported items, signatures,
/// doc comments, and spans.
fn inspect_single_file(
    file_path: &Path,
    root_dir: &Path,
    is_std: bool,
    include_fields_in_items: bool,
    include_source: bool,
    cache: &mut InspectModuleCache,
) -> Result<ModuleMapEntry, String> {
    let (source, program, merged_program) = load_program_for_inspect(file_path, cache)?;
    let (typed, _type_errs) = ichor_typeck::check_program_lossy(&merged_program);

    let module = module_name_for_file(file_path, root_dir, is_std);
    let display_path = file_path
        .strip_prefix(root_dir)
        .map(|p| {
            if is_std {
                PathBuf::from("std").join(p).display().to_string()
            } else {
                p.display().to_string()
            }
        })
        .unwrap_or_else(|_| file_path.display().to_string());

    let mut imports = Vec::new();
    let mut items = Vec::new();

    for item in &program.items {
        match item {
            Item::Import(imp) => {
                imports.push(imp.path.join("::"));
            }
            Item::Function(f) => {
                let pos = span_to_source_pos(&source, f.span);
                items.push(SymbolInfo {
                    name: f.name.clone(),
                    qualified_name: format!("{}::{}", module, f.name),
                    module: module.clone(),
                    kind: SymbolKind::Function,
                    signature: format_fn_signature(f, &typed),
                    docs: extract_leading_doc_comment(&source, f.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, f.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::ExternFn(ef) => {
                let pos = span_to_source_pos(&source, ef.span);
                items.push(SymbolInfo {
                    name: ef.name.clone(),
                    qualified_name: format!("{}::{}", module, ef.name),
                    module: module.clone(),
                    kind: SymbolKind::ExternFn,
                    signature: format_extern_fn_signature(ef),
                    docs: extract_leading_doc_comment(&source, ef.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, ef.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::Struct(s) => {
                let pos = span_to_source_pos(&source, s.span);
                items.push(SymbolInfo {
                    name: s.name.clone(),
                    qualified_name: format!("{}::{}", module, s.name),
                    module: module.clone(),
                    kind: SymbolKind::Struct,
                    signature: format_struct_signature(s, &typed),
                    docs: extract_leading_doc_comment(&source, s.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, s.span)
                    } else {
                        None
                    },
                    is_std,
                });
                if include_fields_in_items {
                    for field in &s.fields {
                        let fpos = span_to_source_pos(&source, field.span);
                        items.push(SymbolInfo {
                            name: format!("{}.{}", s.name, field.name),
                            qualified_name: format!("{}::{}::{}", module, s.name, field.name),
                            module: module.clone(),
                            kind: SymbolKind::Field,
                            signature: format_field_signature(&s.name, field, &typed),
                            docs: extract_leading_doc_comment(&source, field.span),
                            file: display_path.clone(),
                            span: Some(fpos.into()),
                            source: if include_source {
                                slice_source(&source, field.span)
                            } else {
                                None
                            },
                            is_std,
                        });
                    }
                }
            }
            Item::Static(st) => {
                let pos = span_to_source_pos(&source, st.span);
                items.push(SymbolInfo {
                    name: st.name.clone(),
                    qualified_name: format!("{}::{}", module, st.name),
                    module: module.clone(),
                    kind: SymbolKind::Static,
                    signature: format_static_signature(st, &typed),
                    docs: extract_leading_doc_comment(&source, st.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, st.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::TraitImpl(ti) => {
                let pos = span_to_source_pos(&source, ti.span);
                let impl_name = format!(
                    "{}{} for {}",
                    if ti.is_negative { "!" } else { "" },
                    ti.trait_kind,
                    ti.target_type
                );
                items.push(SymbolInfo {
                    name: impl_name.clone(),
                    qualified_name: format!("{}::{}", module, impl_name),
                    module: module.clone(),
                    kind: SymbolKind::TraitImpl,
                    signature: format_trait_impl_signature(ti),
                    docs: extract_leading_doc_comment(&source, ti.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, ti.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::Const(c) => {
                let pos = span_to_source_pos(&source, c.span);
                items.push(SymbolInfo {
                    name: c.name.clone(),
                    qualified_name: format!("{}::{}", module, c.name),
                    module: module.clone(),
                    kind: SymbolKind::Const,
                    signature: format_const_signature(c, &typed),
                    docs: extract_leading_doc_comment(&source, c.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, c.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::Mod(m) => {
                let pos = span_to_source_pos(&source, m.span);
                items.push(SymbolInfo {
                    name: m.name.clone(),
                    qualified_name: format!("{}::{}", module, m.name),
                    module: module.clone(),
                    kind: SymbolKind::Mod,
                    signature: format_mod_signature(m),
                    docs: extract_leading_doc_comment(&source, m.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, m.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::TypeAlias(ta) => {
                let pos = span_to_source_pos(&source, ta.span);
                items.push(SymbolInfo {
                    name: ta.name.clone(),
                    qualified_name: format!("{}::{}", module, ta.name),
                    module: module.clone(),
                    kind: SymbolKind::TypeAlias,
                    signature: format_type_alias_signature(ta),
                    docs: extract_leading_doc_comment(&source, ta.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, ta.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::Enum(e) => {
                let pos = span_to_source_pos(&source, e.span);
                items.push(SymbolInfo {
                    name: e.name.clone(),
                    qualified_name: format!("{}::{}", module, e.name),
                    module: module.clone(),
                    kind: SymbolKind::Enum,
                    signature: format_enum_signature(e, &typed),
                    docs: extract_leading_doc_comment(&source, e.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, e.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::Trait(tr) => {
                let pos = span_to_source_pos(&source, tr.span);
                items.push(SymbolInfo {
                    name: tr.name.clone(),
                    qualified_name: format!("{}::{}", module, tr.name),
                    module: module.clone(),
                    kind: SymbolKind::Trait,
                    signature: format_trait_signature(tr),
                    docs: extract_leading_doc_comment(&source, tr.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, tr.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
            Item::Impl(imp) => {
                let pos = span_to_source_pos(&source, imp.span);
                let target_str = format_type_expr(&imp.target_type);
                let impl_name = match &imp.trait_ref {
                    Some(tr) => format!("{} for {}", format_type_expr(tr), target_str),
                    None => target_str.clone(),
                };
                items.push(SymbolInfo {
                    name: impl_name.clone(),
                    qualified_name: format!("{}::{}", module, impl_name),
                    module: module.clone(),
                    kind: SymbolKind::Impl,
                    signature: format_impl_signature(imp),
                    docs: extract_leading_doc_comment(&source, imp.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, imp.span)
                    } else {
                        None
                    },
                    is_std,
                });
                if include_fields_in_items {
                    for method in &imp.methods {
                        let mpos = span_to_source_pos(&source, method.span);
                        items.push(SymbolInfo {
                            name: method.name.clone(),
                            qualified_name: format!("{}::{}::{}", module, target_str, method.name),
                            module: module.clone(),
                            kind: SymbolKind::Function,
                            signature: format_fn_signature(method, &typed),
                            docs: extract_leading_doc_comment(&source, method.span),
                            file: display_path.clone(),
                            span: Some(mpos.into()),
                            source: if include_source {
                                slice_source(&source, method.span)
                            } else {
                                None
                            },
                            is_std,
                        });
                    }
                }
            }
            Item::Effect(ef) => {
                let pos = span_to_source_pos(&source, ef.span);
                items.push(SymbolInfo {
                    name: ef.name.clone(),
                    qualified_name: format!("{}::{}", module, ef.name),
                    module: module.clone(),
                    kind: SymbolKind::Effect,
                    signature: format_effect_signature(ef, &typed),
                    docs: extract_leading_doc_comment(&source, ef.span),
                    file: display_path.clone(),
                    span: Some(pos.into()),
                    source: if include_source {
                        slice_source(&source, ef.span)
                    } else {
                        None
                    },
                    is_std,
                });
            }
        }
    }

    Ok(ModuleMapEntry {
        module,
        path: display_path,
        imports,
        items,
    })
}

/// Resolves a target path or `std` query and maps all discovered `.ichor` modules using the compiler frontend.
pub fn map_target(target: Option<&str>) -> Result<MapReport, String> {
    let ver = active_toolchain_version();
    if let Some(t) = target {
        if t == "std" || t.starts_with("std::") {
            let std_dir = locate_std_dir(None).ok_or_else(|| {
                "could not locate Ichor standard library `std/` directory\n  hint: set `ICHOR_STD_PATH` to the directory containing `std/`".to_string()
            })?;
            let sub = t.strip_prefix("std::");
            let scan_path = if let Some(rest) = sub {
                let rel_parts: Vec<&str> = rest.split("::").filter(|s| !s.is_empty()).collect();
                let mut candidate = std_dir.clone();
                for p in &rel_parts {
                    candidate.push(p);
                }
                let as_file = candidate.with_extension("ichor");
                if as_file.is_file() {
                    as_file
                } else if candidate.is_dir() {
                    candidate
                } else {
                    return Err(format!(
                        "standard library module `{}` not found under `{}`\n  hint: run `ichor map std` to list available stdlib modules",
                        t,
                        std_dir.display()
                    ));
                }
            } else {
                std_dir.clone()
            };
            let files = discover_project_ichor_files(&scan_path, true)?;
            if files.is_empty() {
                return Err(format!(
                    "no `.ichor` files found for `{}` under `{}`",
                    t,
                    std_dir.display()
                ));
            }
            let mut cache = InspectModuleCache::default();
            let mut modules = Vec::with_capacity(files.len());
            for f in &files {
                modules.push(inspect_single_file(f, &std_dir, true, false, false, &mut cache)?);
            }
            return Ok(MapReport {
                version: ver,
                root: t.to_string(),
                modules,
            });
        }
    }

    let raw_path = match target {
        Some(t) => PathBuf::from(t),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };

    if !raw_path.exists() {
        return Err(format!(
            "target path `{}` does not exist\n  hint: pass a `.ichor` file, project directory, `ichor.toml`, or `std`",
            raw_path.display()
        ));
    }

    let effective_path = if raw_path.is_file()
        && raw_path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n == MANIFEST_FILENAME)
            .unwrap_or(false)
    {
        raw_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        raw_path.clone()
    };

    let root_dir = if effective_path.is_file() {
        effective_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        effective_path.clone()
    };

    let files = discover_project_ichor_files(&effective_path, false)?;
    if files.is_empty() {
        return Err(format!(
            "no `.ichor` source files found in `{}`\n  hint: run `ichor new <name>` to create a project or pass a `.ichor` file path",
            effective_path.display()
        ));
    }

    let mut cache = InspectModuleCache::default();
    let mut modules = Vec::with_capacity(files.len());
    for f in &files {
        modules.push(inspect_single_file(f, &root_dir, false, false, false, &mut cache)?);
    }

    Ok(MapReport {
        version: ver,
        root: effective_path.display().to_string(),
        modules,
    })
}

/// Searches user project files, `std/`, and compiler built-ins for a symbol matching `query`.
pub fn show_symbol(
    query: &str,
    search_path: Option<&Path>,
    include_source: bool,
) -> Result<ShowReport, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(
            "missing symbol name for `ichor show`\n  hint: run `ichor show <symbol> [--docs] [--source] [--json]`".to_string(),
        );
    }

    let ver = active_toolchain_version();
    let mut all_symbols: Vec<SymbolInfo> = Vec::new();

    // 1. User project symbols
    let base_path = match search_path {
        Some(p) => {
            if !p.exists() {
                return Err(format!(
                    "search path `{}` does not exist\n  hint: pass an existing `.ichor` file or directory to `--path`",
                    p.display()
                ));
            }
            p.to_path_buf()
        }
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let user_root = if base_path.is_file() {
        base_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    } else {
        base_path.clone()
    };
    let mut cache = InspectModuleCache::default();
    if let Ok(user_files) = discover_project_ichor_files(&base_path, false) {
        for f in &user_files {
            if let Ok(entry) =
                inspect_single_file(f, &user_root, false, true, include_source, &mut cache)
            {
                all_symbols.extend(entry.items);
            }
        }
    }

    // 2. Standard library symbols (if locatable)
    if let Some(std_dir) = locate_std_dir(Some(&base_path)) {
        if let Ok(std_files) = discover_project_ichor_files(&std_dir, true) {
            for f in &std_files {
                if let Ok(entry) =
                    inspect_single_file(f, &std_dir, true, true, include_source, &mut cache)
                {
                    all_symbols.extend(entry.items);
                }
            }
        }
    }

    // 3. Built-in compiler intrinsics
    for (name, sig, doc) in BUILTIN_SYMBOLS {
        all_symbols.push(SymbolInfo {
            name: (*name).to_string(),
            qualified_name: format!("builtin::{}", name),
            module: "builtin".to_string(),
            kind: SymbolKind::Builtin,
            signature: (*sig).to_string(),
            docs: Some((*doc).to_string()),
            file: "<builtin>".to_string(),
            span: None,
            source: None,
            is_std: true,
        });
    }

    // Match ranking:
    //   0 = exact qualified_name match
    //   1 = exact field match (Struct.field or Struct::field)
    //   2 = suffix qualified match (e.g. `lib::add` matching `src::lib::add`)
    //   3 = exact unqualified name match (user symbols first, then std/builtins)
    let dot_norm = trimmed.replace("::", ".");
    let colon_norm = trimmed.replace('.', "::");
    let mut ranked: Vec<(u8, bool, SymbolInfo)> = Vec::new();
    for sym in &all_symbols {
        let rank = if sym.qualified_name == trimmed || sym.qualified_name == colon_norm {
            Some(0)
        } else if sym.kind == SymbolKind::Field
            && (sym.name == trimmed || sym.name == dot_norm)
        {
            Some(1)
        } else if trimmed.contains("::")
            && sym.qualified_name.ends_with(&format!("::{}", trimmed))
        {
            Some(2)
        } else if sym.name == trimmed {
            Some(3)
        } else {
            None
        };
        if let Some(r) = rank {
            ranked.push((r, sym.is_std, sym.clone()));
        }
    }

    if ranked.is_empty() {
        let mut candidate_set: BTreeSet<&str> = BTreeSet::new();
        for s in &all_symbols {
            candidate_set.insert(s.name.as_str());
            candidate_set.insert(s.qualified_name.as_str());
        }
        let candidates: Vec<&str> = candidate_set.into_iter().collect();
        let suggestions = suggest_near_names(trimmed, candidates, 3);
        let mut msg = format!("unresolved symbol `{}`", trimmed);
        if !suggestions.is_empty() {
            msg.push_str(&format!("\n  did you mean: {}", suggestions.join(", ")));
        }
        msg.push_str(
            "\n  hint: run `ichor map --sig` to list project symbols or `ichor map std --sig` for standard library symbols",
        );
        return Err(msg);
    }

    ranked.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.qualified_name.cmp(&b.2.qualified_name))
    });

    // Deduplicate identical (qualified_name, file, start_byte) entries
    let mut matches: Vec<SymbolInfo> = Vec::new();
    for (_, _, sym) in ranked {
        let dup = matches.iter().any(|m| {
            m.qualified_name == sym.qualified_name
                && m.file == sym.file
                && m.span.as_ref().map(|s| s.start_byte)
                    == sym.span.as_ref().map(|s| s.start_byte)
        });
        if !dup {
            matches.push(sym);
        }
    }

    Ok(ShowReport {
        version: ver,
        query: trimmed.to_string(),
        matches,
    })
}

/// Renders a `MapReport` for human-readable terminal display.
pub fn render_map_text(report: &MapReport, show_sig: bool) -> String {
    let mut out = String::new();
    for (idx, m) in report.modules.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push_str(&format!("module {} ({})\n", m.module, m.path));
        if !m.imports.is_empty() {
            out.push_str(&format!("  imports: {}\n", m.imports.join(", ")));
        }
        if m.items.is_empty() {
            out.push_str("  (no exported items)\n");
            continue;
        }
        for item in &m.items {
            let line_suffix = item
                .span
                .as_ref()
                .map(|sp| format!("  [L{}]", sp.start_line))
                .unwrap_or_default();
            if show_sig {
                out.push_str(&format!("  {}{}\n", item.signature, line_suffix));
            } else {
                out.push_str(&format!(
                    "  {:<9} {}{}\n",
                    item.kind.as_str(),
                    item.name,
                    line_suffix
                ));
            }
        }
    }
    out
}

fn render_span_json(span: &Option<SymbolSpanInfo>) -> String {
    match span {
        Some(sp) => format!(
            "{{ \"start_byte\": {}, \"end_byte\": {}, \"start_line\": {}, \"start_col\": {}, \"end_line\": {}, \"end_col\": {} }}",
            sp.start_byte, sp.end_byte, sp.start_line, sp.start_col, sp.end_line, sp.end_col
        ),
        None => "null".to_string(),
    }
}

fn render_symbol_json(sym: &SymbolInfo, indent: &str, include_module: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!("{indent}{{\n"));
    out.push_str(&format!("{indent}  \"name\": {},\n", json_escape(&sym.name)));
    out.push_str(&format!(
        "{indent}  \"qualified_name\": {},\n",
        json_escape(&sym.qualified_name)
    ));
    if include_module {
        out.push_str(&format!(
            "{indent}  \"module\": {},\n",
            json_escape(&sym.module)
        ));
    }
    out.push_str(&format!(
        "{indent}  \"kind\": {},\n",
        json_escape(sym.kind.as_str())
    ));
    out.push_str(&format!(
        "{indent}  \"signature\": {},\n",
        json_escape(&sym.signature)
    ));
    match &sym.docs {
        Some(d) => out.push_str(&format!("{indent}  \"docs\": {},\n", json_escape(d))),
        None => out.push_str(&format!("{indent}  \"docs\": null,\n")),
    }
    out.push_str(&format!("{indent}  \"file\": {},\n", json_escape(&sym.file)));
    if let Some(src) = &sym.source {
        out.push_str(&format!(
            "{indent}  \"span\": {},\n",
            render_span_json(&sym.span)
        ));
        out.push_str(&format!("{indent}  \"source\": {}\n", json_escape(src)));
    } else {
        out.push_str(&format!(
            "{indent}  \"span\": {}\n",
            render_span_json(&sym.span)
        ));
    }
    out.push_str(&format!("{indent}}}"));
    out
}

/// Renders a `MapReport` as structured JSON.
pub fn render_map_json(report: &MapReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"version\": {},\n", json_escape(&report.version)));
    out.push_str(&format!("  \"root\": {},\n", json_escape(&report.root)));
    out.push_str("  \"modules\": [\n");
    for (mi, m) in report.modules.iter().enumerate() {
        out.push_str("    {\n");
        out.push_str(&format!("      \"module\": {},\n", json_escape(&m.module)));
        out.push_str(&format!("      \"path\": {},\n", json_escape(&m.path)));
        let imps: Vec<String> = m.imports.iter().map(|s| json_escape(s)).collect();
        out.push_str(&format!("      \"imports\": [{}],\n", imps.join(", ")));
        out.push_str("      \"items\": [\n");
        for (ii, item) in m.items.iter().enumerate() {
            out.push_str(&render_symbol_json(item, "        ", false));
            if ii + 1 < m.items.len() {
                out.push_str(",\n");
            } else {
                out.push('\n');
            }
        }
        out.push_str("      ]\n");
        if mi + 1 < report.modules.len() {
            out.push_str("    },\n");
        } else {
            out.push_str("    }\n");
        }
    }
    out.push_str("  ]\n}\n");
    out
}

/// Renders a `ShowReport` for human-readable terminal display.
pub fn render_show_text(report: &ShowReport, show_docs: bool, show_source: bool) -> String {
    let mut out = String::new();
    for (idx, sym) in report.matches.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n---\n\n");
        }
        let loc = match &sym.span {
            Some(sp) => format!("{}:{}:{}", sym.file, sp.start_line, sp.start_col),
            None => sym.file.clone(),
        };
        out.push_str(&format!(
            "{} [{}] ({})\n",
            sym.qualified_name,
            sym.kind.as_str(),
            loc
        ));
        out.push_str(&format!("  {}\n", sym.signature));
        if show_docs || sym.docs.is_some() {
            match &sym.docs {
                Some(doc) => {
                    out.push_str("\nDocs:\n");
                    for line in doc.lines() {
                        out.push_str(&format!("  {}\n", line));
                    }
                }
                None if show_docs => {
                    out.push_str("\nDocs:\n  (no doc comment)\n");
                }
                None => {}
            }
        }
        if show_source {
            if let Some(src) = &sym.source {
                out.push_str("\nSource:\n");
                for line in src.lines() {
                    out.push_str(&format!("  {}\n", line));
                }
            }
        }
    }
    out
}

/// Renders a `ShowReport` as structured JSON.
pub fn render_show_json(report: &ShowReport) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!("  \"version\": {},\n", json_escape(&report.version)));
    out.push_str(&format!("  \"query\": {},\n", json_escape(&report.query)));
    out.push_str("  \"matches\": [\n");
    for (i, sym) in report.matches.iter().enumerate() {
        out.push_str(&render_symbol_json(sym, "    ", true));
        if i + 1 < report.matches.len() {
            out.push_str(",\n");
        } else {
            out.push('\n');
        }
    }
    out.push_str("  ]\n}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

    fn temp_test_dir(tag: &str) -> PathBuf {
        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ichor_inspect_{}_{}_{}",
            tag,
            std::process::id(),
            id
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    #[test]
    fn inspect_covers_all_12_non_import_ast_items() {
        let dir = temp_test_dir("all12");
        let sub_file = dir.join("helper.ichor");
        std::fs::write(&sub_file, "pub struct HelperVal { v: i64 }\n").unwrap();

        let src = r#"
/// External submodule declaration.
mod helper;

/// Constant limit.
const MAX_ITEMS: i64 = 64;

/// Static counter.
static mut COUNTER: i64 = 0;

/// Type alias for IDs.
type ItemId = i64;

/// Extern C hook.
extern "C" fn c_hook(x: i64) -> i64; // SAFETY-REVIEW: test fixture for inspect ExternFn item

/// Main struct.
struct Widget {
    id: ItemId,
}

/// Marker trait impl.
unsafe impl Send for Widget {}

/// Color enum.
enum Color {
    Red,
    Rgb(i64, i64, i64),
}

/// Drawable trait.
trait Drawable {
    fn draw(self: &Widget) -> i64;
}

/// Trait implementation.
impl Drawable for Widget {
    fn draw(self: &Widget) -> i64 {
        return self.id;
    }
}

/// Logger effect.
effect Logger {
    fn log(code: i64);
}

/// Top-level function.
fn make_widget(id: ItemId) -> Widget {
    return Widget { id: id };
}
"#;
        let main_file = dir.join("main.ichor");
        std::fs::write(&main_file, src).unwrap();

        let report = map_target(Some(main_file.to_str().unwrap())).expect("map_target succeeds");
        assert_eq!(report.modules.len(), 1);
        let items = &report.modules[0].items;

        let find = |kind: SymbolKind, name_substr: &str| -> &SymbolInfo {
            items
                .iter()
                .find(|s| s.kind == kind && s.name.contains(name_substr))
                .unwrap_or_else(|| {
                    panic!(
                        "missing symbol kind={:?} name~=`{}`; got: {:?}",
                        kind,
                        name_substr,
                        items
                            .iter()
                            .map(|i| (i.kind, i.name.as_str(), i.signature.as_str()))
                            .collect::<Vec<_>>()
                    )
                })
        };

        // 1. Mod
        let m = find(SymbolKind::Mod, "helper");
        assert_eq!(m.signature, "mod helper");
        assert_eq!(m.docs.as_deref(), Some("External submodule declaration."));
        assert!(m.span.is_some());

        // 2. Const
        let c = find(SymbolKind::Const, "MAX_ITEMS");
        assert_eq!(c.signature, "const MAX_ITEMS: i64");
        assert_eq!(c.docs.as_deref(), Some("Constant limit."));
        assert!(c.span.is_some());

        // 3. Static
        let st = find(SymbolKind::Static, "COUNTER");
        assert_eq!(st.signature, "static mut COUNTER: i64");
        assert_eq!(st.docs.as_deref(), Some("Static counter."));

        // 4. TypeAlias
        let ta = find(SymbolKind::TypeAlias, "ItemId");
        assert_eq!(ta.signature, "type ItemId = i64");
        assert_eq!(ta.docs.as_deref(), Some("Type alias for IDs."));

        // 5. ExternFn
        let ef = find(SymbolKind::ExternFn, "c_hook");
        assert_eq!(ef.signature, "extern \"C\" fn c_hook(x: i64) -> i64");
        assert_eq!(ef.docs.as_deref(), Some("Extern C hook."));

        // 6. Struct
        let s = find(SymbolKind::Struct, "Widget");
        assert!(s.signature.starts_with("struct Widget {"));
        assert_eq!(s.docs.as_deref(), Some("Main struct."));

        // 7. TraitImpl
        let ti = find(SymbolKind::TraitImpl, "Send for Widget");
        assert_eq!(ti.signature, "unsafe impl Send for Widget");
        assert_eq!(ti.docs.as_deref(), Some("Marker trait impl."));

        // 8. Enum
        let en = find(SymbolKind::Enum, "Color");
        assert!(en.signature.contains("enum Color {"));
        assert!(en.signature.contains("Red"));
        assert!(en.signature.contains("Rgb(i64, i64, i64)"));
        assert_eq!(en.docs.as_deref(), Some("Color enum."));

        // 9. Trait
        let tr = find(SymbolKind::Trait, "Drawable");
        assert!(tr.signature.contains("trait Drawable"));
        assert!(tr.signature.contains("fn draw("));
        assert_eq!(tr.docs.as_deref(), Some("Drawable trait."));

        // 10. Impl
        let im = find(SymbolKind::Impl, "Drawable for Widget");
        assert_eq!(im.signature, "impl Drawable for Widget");
        assert_eq!(im.docs.as_deref(), Some("Trait implementation."));

        // 11. Effect
        let eff = find(SymbolKind::Effect, "Logger");
        assert!(eff.signature.contains("effect Logger"));
        assert!(eff.signature.contains("fn log(code: i64)"));
        assert_eq!(eff.docs.as_deref(), Some("Logger effect."));

        // 12. Function
        let f = find(SymbolKind::Function, "make_widget");
        assert!(f.signature.contains("fn make_widget("));
        assert!(f.signature.contains("-> Widget"));
        assert_eq!(f.docs.as_deref(), Some("Top-level function."));

        // Also verify `show_symbol` finds all newly supported kinds.
        for query in ["MAX_ITEMS", "ItemId", "Color", "Drawable", "Logger", "helper"] {
            let show = show_symbol(query, Some(&main_file), true)
                .unwrap_or_else(|e| panic!("show_symbol(`{}`) failed: {}", query, e));
            assert!(!show.matches.is_empty(), "no matches for `{}`", query);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_resolves_cross_module_types_and_caches_imports() {
        let dir = temp_test_dir("cross_mod");
        let types_file = dir.join("types.ichor");
        std::fs::write(
            &types_file,
            "pub struct Point { x: i64, y: i64 }\npub enum Shape { Circle(i64), Rect(Point) }\n",
        )
        .unwrap();

        let consumer_file = dir.join("consumer.ichor");
        std::fs::write(
            &consumer_file,
            "import types;\nfn make_point(x: i64, y: i64) -> Point {\n    return Point { x: x, y: y };\n}\nfn inspect_shape(s: Shape) -> i64 { return 0; }\n",
        )
        .unwrap();

        let mut cache = InspectModuleCache::default();
        let entry = inspect_single_file(&consumer_file, &dir, false, false, false, &mut cache)
            .expect("inspect consumer succeeds");
        assert_eq!(cache.parsed.len(), 2, "expected both consumer and imported types cached");

        // Only consumer's own items should be emitted (not types.ichor's items).
        assert_eq!(entry.items.len(), 2);
        let mk = entry.items.iter().find(|s| s.name == "make_point").unwrap();
        assert_eq!(mk.signature, "fn make_point(x: i64, y: i64) -> Point");
        let sh = entry.items.iter().find(|s| s.name == "inspect_shape").unwrap();
        assert_eq!(sh.signature, "fn inspect_shape(s: Shape) -> i64");

        // Inspecting again reuses cache without growing it.
        let _ = inspect_single_file(&types_file, &dir, false, false, false, &mut cache)
            .expect("inspect types succeeds");
        assert_eq!(cache.parsed.len(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_handles_cyclic_imports_and_missing_imports_gracefully() {
        let dir = temp_test_dir("cycle_missing");
        let a_file = dir.join("a.ichor");
        let b_file = dir.join("b.ichor");
        std::fs::write(
            &a_file,
            "import b;\nimport nonexistent::missing_mod;\nstruct A { v: i64 }\nfn from_a(x: B) -> A { return A { v: x.w }; }\n",
        )
        .unwrap();
        std::fs::write(
            &b_file,
            "import a;\nstruct B { w: i64 }\nfn from_b(x: A) -> B { return B { w: x.v }; }\n",
        )
        .unwrap();

        let mut cache = InspectModuleCache::default();
        let entry_a = inspect_single_file(&a_file, &dir, false, false, false, &mut cache)
            .expect("cyclic + missing import should not fail or infinite-loop");
        let fn_a = entry_a.items.iter().find(|s| s.name == "from_a").unwrap();
        assert_eq!(fn_a.signature, "fn from_a(x: B) -> A");

        let _ = std::fs::remove_dir_all(&dir);
    }
}

