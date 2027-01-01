use std::collections::HashMap;

use ichor_ast::*;
use ichor_lexer::{Token, TokenKind};
use ichor_span::Span;
use ichor_typeck::{Type, TypedProgram};

use crate::protocol::{FoldingRange, Position};
use crate::text::LineIndex;

/// Canonical identity for any symbol in an Ichor workspace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SymbolKey {
    Function(String),
    Struct(String),
    Enum(String),
    EnumVariant {
        enum_name: String,
        variant_name: String,
    },
    Trait(String),
    TraitMethod {
        trait_name: String,
        method_name: String,
    },
    Method {
        type_name: String,
        method_name: String,
    },
    Impl(String),
    Const(String),
    Static(String),
    TypeAlias(String),
    Effect(String),
    EffectOp {
        effect_name: String,
        op_name: String,
    },
    Field {
        struct_name: String,
        field_name: String,
    },
    Local {
        uri: String,
        fn_name: String,
        def_offset: usize,
    },
    Param {
        uri: String,
        fn_name: String,
        def_offset: usize,
    },
    Module(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKindTag {
    Function,
    Struct,
    Enum,
    EnumVariant,
    Trait,
    Method,
    Impl,
    Const,
    Static,
    TypeAlias,
    Effect,
    Field,
    Local,
    Param,
    Module,
}

#[derive(Debug, Clone)]
pub struct SymbolDef {
    pub key: SymbolKey,
    pub name: String,
    pub kind: SymbolKindTag,
    pub uri: String,
    pub name_span: Span,
    pub full_span: Span,
    pub container: Option<String>,
    pub detail: String,
    pub mutable: bool,
    pub is_external: bool,
}

#[derive(Debug, Clone)]
pub struct SymbolOccurrence {
    pub key: SymbolKey,
    pub name: String,
    pub uri: String,
    pub span: Span,
    pub is_definition: bool,
    pub inferred_type: Option<Type>,
}

#[derive(Debug, Clone)]
pub struct LocalVarBinding {
    pub name: String,
    pub key: SymbolKey,
    pub ty: Option<Type>,
    pub mutable: bool,
    pub def_span: Span,
    pub scope_span: Span,
}

#[derive(Debug, Clone, Default)]
pub struct FileIndex {
    pub defs: Vec<SymbolDef>,
    pub occurrences: Vec<SymbolOccurrence>,
    pub local_bindings: Vec<LocalVarBinding>,
}

impl FileIndex {
    /// Finds the tightest symbol occurrence covering `byte_offset`.
    pub fn occurrence_at(&self, byte_offset: usize) -> Option<&SymbolOccurrence> {
        self.occurrences
            .iter()
            .filter(|occ| {
                byte_offset >= occ.span.start
                    && (byte_offset < occ.span.end
                        || (byte_offset == occ.span.end && occ.span.end > occ.span.start))
            })
            .min_by_key(|occ| occ.span.end.saturating_sub(occ.span.start))
    }

    /// Returns all local bindings visible at `byte_offset`, with inner shadowing outer.
    pub fn visible_locals_at(&self, byte_offset: usize) -> Vec<&LocalVarBinding> {
        let mut by_name: HashMap<&str, &LocalVarBinding> = HashMap::new();
        for b in &self.local_bindings {
            if byte_offset >= b.def_span.start
                && byte_offset >= b.scope_span.start
                && byte_offset <= b.scope_span.end
            {
                match by_name.get(b.name.as_str()) {
                    Some(prev) if prev.def_span.start > b.def_span.start => {}
                    _ => {
                        by_name.insert(b.name.as_str(), b);
                    }
                }
            }
        }
        let mut list: Vec<&LocalVarBinding> = by_name.into_values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }
}

/// Built-in compiler intrinsics with their signatures and docs.
pub fn builtin_signature(name: &str) -> Option<(&'static str, &'static str)> {
    match name {
        "print_i64" => Some(("fn print_i64(value: i64)", "Prints a 64-bit signed integer to stdout.")),
        "println_i64" => Some(("fn println_i64(value: i64)", "Prints a 64-bit signed integer followed by a newline.")),
        "print_f64" => Some(("fn print_f64(value: f64)", "Prints a 64-bit floating-point number to stdout.")),
        "println_f64" => Some(("fn println_f64(value: f64)", "Prints a 64-bit floating-point number followed by a newline.")),
        "print_bool" => Some(("fn print_bool(value: bool)", "Prints a boolean value to stdout.")),
        "println_bool" => Some(("fn println_bool(value: bool)", "Prints a boolean value followed by a newline.")),
        "box_new" => Some(("fn box_new<T>(value: T) -> Box<T>", "Allocates `value` on the heap with deterministic RAII drop.")),
        "mem_alloc" => Some(("fn mem_alloc(size: i64, align: i64) -> u64", "Allocates raw heap memory with the given size and alignment.")),
        "mem_realloc" => Some(("fn mem_realloc(ptr: u64, old_size: i64, new_size: i64, align: i64) -> u64", "Reallocates raw heap memory.")),
        "mem_dealloc" => Some(("fn mem_dealloc(ptr: u64, size: i64, align: i64)", "Deallocates raw heap memory.")),
        "mem_read_i64" => Some(("fn mem_read_i64(ptr: u64, offset: i64) -> i64", "Reads an `i64` at `ptr + offset`.")),
        "mem_write_i64" => Some(("fn mem_write_i64(ptr: u64, offset: i64, value: i64)", "Writes an `i64` at `ptr + offset`.")),
        "mem_read_u64" => Some(("fn mem_read_u64(ptr: u64, offset: i64) -> u64", "Reads a `u64` at `ptr + offset`.")),
        "mem_write_u64" => Some(("fn mem_write_u64(ptr: u64, offset: i64, value: u64)", "Writes a `u64` at `ptr + offset`.")),
        "mem_read_u8" => Some(("fn mem_read_u8(ptr: u64, offset: i64) -> i64", "Reads an unsigned byte at `ptr + offset` as `i64`.")),
        "mem_write_u8" => Some(("fn mem_write_u8(ptr: u64, offset: i64, value: i64)", "Writes a byte at `ptr + offset`.")),
        "mem_copy_bytes" => Some(("fn mem_copy_bytes(dst: u64, src: u64, len: i64)", "Copies `len` bytes from `src` to `dst`.")),
        "mem_zero_bytes" => Some(("fn mem_zero_bytes(ptr: u64, len: i64)", "Zero-initializes `len` bytes starting at `ptr`.")),
        _ => None,
    }
}

pub const ALL_BUILTINS: &[&str] = &[
    "print_i64",
    "println_i64",
    "print_f64",
    "println_f64",
    "print_bool",
    "println_bool",
    "box_new",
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
];

pub const ALL_KEYWORDS: &[&str] = &[
    "fn", "struct", "enum", "trait", "impl", "const", "static", "type", "mod", "use", "import",
    "pub", "let", "mut", "if", "else", "match", "while", "for", "loop", "return", "break",
    "continue", "effect", "true", "false", "as", "self", "Self",
];

pub const ALL_PRIMITIVE_TYPES: &[&str] = &[
    "i8", "u8", "i16", "u16", "i32", "u32", "i64", "u64", "usize", "isize", "f32", "f64", "bool",
    "char", "str", "Box",
];

pub fn is_valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    if ALL_KEYWORDS.contains(&name)
        || ALL_PRIMITIVE_TYPES.contains(&name)
        || builtin_signature(name).is_some()
    {
        return false;
    }
    true
}

/// Finds the first `TokenKind::Ident(target)` whose span falls within `within`.
pub fn find_ident_span_in(tokens: &[Token], target: &str, within: Span) -> Span {
    for tok in tokens {
        if tok.span.start >= within.start && tok.span.end <= within.end {
            if let TokenKind::Ident(ref s) = tok.kind {
                if s == target {
                    return tok.span;
                }
            }
        }
    }
    within
}

/// Finds the last `TokenKind::Ident(target)` whose span falls within `within` (useful for `base.field`).
pub fn find_last_ident_span_in(tokens: &[Token], target: &str, within: Span) -> Span {
    for tok in tokens.iter().rev() {
        if tok.span.start >= within.start && tok.span.end <= within.end {
            if let TokenKind::Ident(ref s) = tok.kind {
                if s == target {
                    return tok.span;
                }
            }
        }
    }
    within
}

/// Unwraps references and `Box<T>` to find an underlying struct/enum/generic type name.
pub fn unwrap_struct_name(ty: &Type) -> Option<&str> {
    match ty {
        Type::Struct(s) | Type::Enum(s) | Type::Generic { name: s, .. } => Some(s.as_str()),
        Type::Ref { inner, .. } => unwrap_struct_name(inner),
        Type::Box(inner) => unwrap_struct_name(inner),
        _ => None,
    }
}

pub fn extract_type_expr_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Named(s) => Some(s.clone()),
        TypeExprKind::Generic { name, .. } => Some(name.clone()),
        TypeExprKind::Path(segs) => segs.last().cloned(),
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner) => extract_type_expr_name(inner),
        _ => None,
    }
}

pub fn format_impl_title(imp: &ImplDef) -> String {
    let target = format_type_expr(&imp.target_type);
    if let Some(tr) = &imp.trait_ref {
        format!("impl {} for {}", format_type_expr(tr), target)
    } else {
        format!("impl {}", target)
    }
}

pub fn format_fn_signature(f: &FnDef, typed: &TypedProgram) -> String {
    if let Some(sig) = typed.functions.get(&f.name) {
        let params: Vec<String> = sig
            .params
            .iter()
            .map(|(n, m, t)| {
                if *m {
                    format!("mut {}: {}", n, t)
                } else {
                    format!("{}: {}", n, t)
                }
            })
            .collect();
        if sig.return_type == Type::Unit {
            format!("fn {}({})", sig.name, params.join(", "))
        } else {
            format!("fn {}({}) -> {}", sig.name, params.join(", "), sig.return_type)
        }
    } else {
        let params: Vec<String> = f
            .params
            .iter()
            .map(format_param)
            .collect();
        match &f.return_type {
            Some(rt) => format!("fn {}({}) -> {}", f.name, params.join(", "), format_type_expr(rt)),
            None => format!("fn {}({})", f.name, params.join(", ")),
        }
    }
}

pub fn format_fn_sig_def(sig: &FnSigDef, prefix: Option<&str>) -> String {
    let params: Vec<String> = sig.params.iter().map(format_param).collect();
    let name = match prefix {
        Some(p) => format!("{}::{}", p, sig.name),
        None => sig.name.clone(),
    };
    match &sig.return_type {
        Some(rt) => format!("fn {}({}) -> {}", name, params.join(", "), format_type_expr(rt)),
        None => format!("fn {}({})", name, params.join(", ")),
    }
}

pub fn format_method_signature(
    trait_name: Option<&str>,
    target_name: &str,
    m: &FnDef,
) -> String {
    let params: Vec<String> = m.params.iter().map(format_param).collect();
    let qualifier = trait_name.unwrap_or(target_name);
    match &m.return_type {
        Some(rt) => format!(
            "fn {}::{}({}) -> {}",
            qualifier,
            m.name,
            params.join(", "),
            format_type_expr(rt)
        ),
        None => format!("fn {}::{}({})", qualifier, m.name, params.join(", ")),
    }
}

fn format_param(p: &Param) -> String {
    if p.name == "self" {
        match &p.ty.kind {
            TypeExprKind::Ref { mutable: true, .. } => "&mut self".to_string(),
            TypeExprKind::Ref { mutable: false, .. } => "&self".to_string(),
            _ if p.mutable => "mut self".to_string(),
            _ => "self".to_string(),
        }
    } else if p.mutable {
        format!("mut {}: {}", p.name, format_type_expr(&p.ty))
    } else {
        format!("{}: {}", p.name, format_type_expr(&p.ty))
    }
}

pub fn format_type_arg(arg: &TypeArg) -> String {
    match arg {
        TypeArg::Type(t) => format_type_expr(t),
        TypeArg::ConstInt(n) => n.to_string(),
    }
}

pub fn format_type_expr(ty: &TypeExpr) -> String {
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
        TypeExprKind::Simd { elem, lanes } => format!("Simd<{}, {}>", format_type_expr(elem), lanes),
        TypeExprKind::Path(segs) => segs.join("::"),
        TypeExprKind::Generic { name, args } => {
            let parts: Vec<String> = args.iter().map(format_type_arg).collect();
            format!("{}<{}>", name, parts.join(", "))
        }
        TypeExprKind::Tuple(elems) => {
            let parts: Vec<String> = elems.iter().map(format_type_expr).collect();
            format!("({})", parts.join(", "))
        }
        TypeExprKind::Slice(inner) => format!("[{}]", format_type_expr(inner)),
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => {
            let parts: Vec<String> = params.iter().map(format_type_expr).collect();
            let prefix = if *is_unsafe { "unsafe " } else { "" };
            match ret {
                Some(r) => format!("{}fn({}) -> {}", prefix, parts.join(", "), format_type_expr(r)),
                None => format!("{}fn({})", prefix, parts.join(", ")),
            }
        }
        TypeExprKind::Error => "<error>".to_string(),
    }
}

fn type_key_for_name(name: &str, typed: &TypedProgram) -> (SymbolKey, Type) {
    if typed.enums.contains_key(name) {
        (SymbolKey::Enum(name.to_string()), Type::Enum(name.to_string()))
    } else {
        (
            SymbolKey::Struct(name.to_string()),
            Type::Struct(name.to_string()),
        )
    }
}

/// Builds a scope-aware symbol index for a single file using its AST, tokens, and merged `TypedProgram`.
pub fn build_file_index(
    uri: &str,
    program: &Program,
    tokens: &[Token],
    typed: &TypedProgram,
    is_external: bool,
    resolved_imports: &HashMap<Vec<String>, String>,
) -> FileIndex {
    let mut index = FileIndex::default();
    for item in &program.items {
        index_item(item, uri, tokens, typed, is_external, resolved_imports, &mut index);
    }
    index
}

fn index_item(
    item: &Item,
    uri: &str,
    tokens: &[Token],
    typed: &TypedProgram,
    is_external: bool,
    resolved_imports: &HashMap<Vec<String>, String>,
    index: &mut FileIndex,
) {
    match item {
        Item::Import(imp) => {
            let mod_path = imp.path.join("::");
            let target_uri = resolved_imports.get(&imp.path).cloned();
            let key = SymbolKey::Module(target_uri.unwrap_or_else(|| mod_path.clone()));
            index.occurrences.push(SymbolOccurrence {
                key,
                name: mod_path,
                uri: uri.to_string(),
                span: imp.span,
                is_definition: false,
                inferred_type: None,
            });
        }
        Item::Mod(m) => {
            let name_span = find_ident_span_in(tokens, &m.name, m.span);
            let target_uri = resolved_imports.get(&vec![m.name.clone()]).cloned();
            let key = SymbolKey::Module(target_uri.unwrap_or_else(|| m.name.clone()));
            let detail = if m.items.is_some() {
                format!("mod {} {{ ... }}", m.name)
            } else {
                format!("mod {};", m.name)
            };
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: m.name.clone(),
                kind: SymbolKindTag::Module,
                uri: uri.to_string(),
                name_span,
                full_span: m.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: m.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: m.items.is_some(),
                inferred_type: None,
            });
            if let Some(sub_items) = &m.items {
                for sub in sub_items {
                    index_item(sub, uri, tokens, typed, is_external, resolved_imports, index);
                }
            }
        }
        Item::Struct(s) => {
            let name_span = find_ident_span_in(tokens, &s.name, s.span);
            let fields_desc: Vec<String> = s
                .fields
                .iter()
                .map(|f| format!("    {}: {},", f.name, format_type_expr(&f.ty)))
                .collect();
            let detail = match &s.kind {
                StructKind::Tuple(tys) => {
                    let parts: Vec<String> = tys.iter().map(format_type_expr).collect();
                    format!("struct {}({});", s.name, parts.join(", "))
                }
                StructKind::Unit => format!("struct {};", s.name),
                StructKind::Named => {
                    if fields_desc.is_empty() {
                        format!("struct {} {{}}", s.name)
                    } else {
                        format!("struct {} {{\n{}\n}}", s.name, fields_desc.join("\n"))
                    }
                }
            };
            let key = SymbolKey::Struct(s.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: s.name.clone(),
                kind: SymbolKindTag::Struct,
                uri: uri.to_string(),
                name_span,
                full_span: s.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: s.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: Some(Type::Struct(s.name.clone())),
            });

            visit_generic_params(&s.generics, uri, typed, index);

            if let StructKind::Tuple(tys) = &s.kind {
                for t in tys {
                    visit_type_expr(t, uri, typed, index);
                }
            }

            for field in &s.fields {
                let f_name_span = find_ident_span_in(tokens, &field.name, field.span);
                let f_key = SymbolKey::Field {
                    struct_name: s.name.clone(),
                    field_name: field.name.clone(),
                };
                let f_ty = typed
                    .structs
                    .get(&s.name)
                    .and_then(|si| si.fields.iter().find(|(n, _)| n == &field.name))
                    .map(|(_, t)| t.clone());
                let detail = format!(
                    "{}.{}: {}",
                    s.name,
                    field.name,
                    f_ty.as_ref()
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| format_type_expr(&field.ty))
                );
                index.defs.push(SymbolDef {
                    key: f_key.clone(),
                    name: field.name.clone(),
                    kind: SymbolKindTag::Field,
                    uri: uri.to_string(),
                    name_span: f_name_span,
                    full_span: field.span,
                    container: Some(s.name.clone()),
                    detail,
                    mutable: false,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: f_key,
                    name: field.name.clone(),
                    uri: uri.to_string(),
                    span: f_name_span,
                    is_definition: true,
                    inferred_type: f_ty,
                });
                visit_type_expr(&field.ty, uri, typed, index);
            }
        }
        Item::Enum(e) => {
            let name_span = find_ident_span_in(tokens, &e.name, e.span);
            let variants_desc: Vec<String> = e
                .variants
                .iter()
                .map(|v| match &v.kind {
                    VariantKind::Unit => format!("    {},", v.name),
                    VariantKind::Tuple(tys) => {
                        let ps: Vec<String> = tys.iter().map(format_type_expr).collect();
                        format!("    {}({}),", v.name, ps.join(", "))
                    }
                    VariantKind::Struct(fs) => {
                        let ps: Vec<String> = fs
                            .iter()
                            .map(|f| format!("{}: {}", f.name, format_type_expr(&f.ty)))
                            .collect();
                        format!("    {} {{ {} }},", v.name, ps.join(", "))
                    }
                })
                .collect();
            let detail = if variants_desc.is_empty() {
                format!("enum {} {{}}", e.name)
            } else {
                format!("enum {} {{\n{}\n}}", e.name, variants_desc.join("\n"))
            };
            let key = SymbolKey::Enum(e.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: e.name.clone(),
                kind: SymbolKindTag::Enum,
                uri: uri.to_string(),
                name_span,
                full_span: e.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: e.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: Some(Type::Enum(e.name.clone())),
            });

            visit_generic_params(&e.generics, uri, typed, index);

            for v in &e.variants {
                let v_name_span = find_ident_span_in(tokens, &v.name, v.span);
                let v_key = SymbolKey::EnumVariant {
                    enum_name: e.name.clone(),
                    variant_name: v.name.clone(),
                };
                let v_detail = match &v.kind {
                    VariantKind::Unit => format!("{}::{}", e.name, v.name),
                    VariantKind::Tuple(tys) => {
                        let ps: Vec<String> = tys.iter().map(format_type_expr).collect();
                        format!("{}::{}({})", e.name, v.name, ps.join(", "))
                    }
                    VariantKind::Struct(fs) => {
                        let ps: Vec<String> = fs
                            .iter()
                            .map(|f| format!("{}: {}", f.name, format_type_expr(&f.ty)))
                            .collect();
                        format!("{}::{} {{ {} }}", e.name, v.name, ps.join(", "))
                    }
                };
                index.defs.push(SymbolDef {
                    key: v_key.clone(),
                    name: v.name.clone(),
                    kind: SymbolKindTag::EnumVariant,
                    uri: uri.to_string(),
                    name_span: v_name_span,
                    full_span: v.span,
                    container: Some(e.name.clone()),
                    detail: v_detail,
                    mutable: false,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: v_key,
                    name: v.name.clone(),
                    uri: uri.to_string(),
                    span: v_name_span,
                    is_definition: true,
                    inferred_type: Some(Type::Enum(e.name.clone())),
                });

                match &v.kind {
                    VariantKind::Unit => {}
                    VariantKind::Tuple(tys) => {
                        for t in tys {
                            visit_type_expr(t, uri, typed, index);
                        }
                    }
                    VariantKind::Struct(fs) => {
                        for f in fs {
                            visit_type_expr(&f.ty, uri, typed, index);
                        }
                    }
                }
            }
        }
        Item::Trait(t) => {
            let name_span = find_ident_span_in(tokens, &t.name, t.span);
            let methods_desc: Vec<String> = t
                .methods
                .iter()
                .map(|m| format!("    {};", format_fn_sig_def(&m.sig, None)))
                .collect();
            let detail = if methods_desc.is_empty() {
                format!("trait {} {{}}", t.name)
            } else {
                format!("trait {} {{\n{}\n}}", t.name, methods_desc.join("\n"))
            };
            let key = SymbolKey::Trait(t.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: t.name.clone(),
                kind: SymbolKindTag::Trait,
                uri: uri.to_string(),
                name_span,
                full_span: t.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: t.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: None,
            });

            visit_generic_params(&t.generics, uri, typed, index);

            for tm in &t.methods {
                let m_name_span = find_ident_span_in(tokens, &tm.sig.name, tm.span);
                let m_key = SymbolKey::TraitMethod {
                    trait_name: t.name.clone(),
                    method_name: tm.sig.name.clone(),
                };
                let m_detail = format_fn_sig_def(&tm.sig, Some(&t.name));
                index.defs.push(SymbolDef {
                    key: m_key.clone(),
                    name: tm.sig.name.clone(),
                    kind: SymbolKindTag::Method,
                    uri: uri.to_string(),
                    name_span: m_name_span,
                    full_span: tm.span,
                    container: Some(t.name.clone()),
                    detail: m_detail,
                    mutable: false,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: m_key,
                    name: tm.sig.name.clone(),
                    uri: uri.to_string(),
                    span: m_name_span,
                    is_definition: true,
                    inferred_type: None,
                });
                for p in &tm.sig.params {
                    visit_type_expr(&p.ty, uri, typed, index);
                }
                if let Some(rt) = &tm.sig.return_type {
                    visit_type_expr(rt, uri, typed, index);
                }
                if let Some(body) = &tm.default_body {
                    let mut scopes = vec![HashMap::new()];
                    visit_block(
                        body,
                        uri,
                        &tm.sig.name,
                        tokens,
                        typed,
                        is_external,
                        &mut scopes,
                        index,
                    );
                }
            }
        }
        Item::Impl(imp) => {
            let impl_title = format_impl_title(imp);
            let target_name = extract_type_expr_name(&imp.target_type)
                .unwrap_or_else(|| format_type_expr(&imp.target_type));
            let trait_name = imp.trait_ref.as_ref().and_then(extract_type_expr_name);
            let impl_key = SymbolKey::Impl(impl_title.clone());
            index.defs.push(SymbolDef {
                key: impl_key,
                name: impl_title.clone(),
                kind: SymbolKindTag::Impl,
                uri: uri.to_string(),
                name_span: imp.target_type.span,
                full_span: imp.span,
                container: None,
                detail: impl_title.clone(),
                mutable: false,
                is_external,
            });

            visit_generic_params(&imp.generics, uri, typed, index);
            if let Some(tr) = &imp.trait_ref {
                visit_type_expr(tr, uri, typed, index);
            }
            visit_type_expr(&imp.target_type, uri, typed, index);

            let self_ty = if typed.enums.contains_key(&target_name) {
                Type::Enum(target_name.clone())
            } else {
                Type::Struct(target_name.clone())
            };

            for ta in &imp.assoc_types {
                let ta_span = find_ident_span_in(tokens, &ta.name, ta.span);
                let ta_key = SymbolKey::TypeAlias(ta.name.clone());
                index.defs.push(SymbolDef {
                    key: ta_key,
                    name: ta.name.clone(),
                    kind: SymbolKindTag::TypeAlias,
                    uri: uri.to_string(),
                    name_span: ta_span,
                    full_span: ta.span,
                    container: Some(impl_title.clone()),
                    detail: format!("type {} = {}", ta.name, format_type_expr(&ta.ty)),
                    mutable: false,
                    is_external,
                });
                visit_type_expr(&ta.ty, uri, typed, index);
            }

            for c in &imp.consts {
                index_const_def(c, Some(&impl_title), uri, tokens, typed, is_external, index);
            }

            for m in &imp.methods {
                let m_name_span = find_ident_span_in(tokens, &m.name, m.span);
                let m_key = SymbolKey::Method {
                    type_name: target_name.clone(),
                    method_name: m.name.clone(),
                };
                let m_detail = format_method_signature(trait_name.as_deref(), &target_name, m);
                index.defs.push(SymbolDef {
                    key: m_key.clone(),
                    name: m.name.clone(),
                    kind: SymbolKindTag::Method,
                    uri: uri.to_string(),
                    name_span: m_name_span,
                    full_span: m.span,
                    container: Some(impl_title.clone()),
                    detail: m_detail,
                    mutable: false,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: m_key,
                    name: m.name.clone(),
                    uri: uri.to_string(),
                    span: m_name_span,
                    is_definition: true,
                    inferred_type: None,
                });

                visit_generic_params(&m.generics, uri, typed, index);
                let mut scopes: Vec<HashMap<String, (SymbolKey, Option<Type>)>> =
                    vec![HashMap::new()];
                let mangled = format!("{}__{}", target_name, m.name);
                let sig = typed.functions.get(&mangled);

                for (p_idx, param) in m.params.iter().enumerate() {
                    let p_name_span = find_ident_span_in(tokens, &param.name, param.span);
                    let p_ty = if param.name == "self" {
                        Some(match &param.ty.kind {
                            TypeExprKind::Ref { mutable, .. } => Type::Ref {
                                mutable: *mutable,
                                inner: Box::new(self_ty.clone()),
                            },
                            _ => self_ty.clone(),
                        })
                    } else {
                        sig.and_then(|s| s.params.get(p_idx))
                            .map(|(_, _, t)| t.clone())
                    };
                    let p_key = SymbolKey::Param {
                        uri: uri.to_string(),
                        fn_name: format!("{}::{}", target_name, m.name),
                        def_offset: p_name_span.start,
                    };
                    let mut_kw = if param.mutable { "mut " } else { "" };
                    let detail = format!(
                        "param {}{}: {}",
                        mut_kw,
                        param.name,
                        p_ty.as_ref()
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| format_type_expr(&param.ty))
                    );
                    index.defs.push(SymbolDef {
                        key: p_key.clone(),
                        name: param.name.clone(),
                        kind: SymbolKindTag::Param,
                        uri: uri.to_string(),
                        name_span: p_name_span,
                        full_span: param.span,
                        container: Some(m.name.clone()),
                        detail,
                        mutable: param.mutable,
                        is_external,
                    });
                    index.occurrences.push(SymbolOccurrence {
                        key: p_key.clone(),
                        name: param.name.clone(),
                        uri: uri.to_string(),
                        span: p_name_span,
                        is_definition: true,
                        inferred_type: p_ty.clone(),
                    });
                    index.local_bindings.push(LocalVarBinding {
                        name: param.name.clone(),
                        key: p_key.clone(),
                        ty: p_ty.clone(),
                        mutable: param.mutable,
                        def_span: p_name_span,
                        scope_span: m.body.span,
                    });
                    scopes[0].insert(param.name.clone(), (p_key, p_ty));
                    if param.name != "self" {
                        visit_type_expr(&param.ty, uri, typed, index);
                    }
                }

                if let Some(rt) = &m.return_type {
                    visit_type_expr(rt, uri, typed, index);
                }

                visit_block(
                    &m.body,
                    uri,
                    &m.name,
                    tokens,
                    typed,
                    is_external,
                    &mut scopes,
                    index,
                );
            }
        }
        Item::TraitImpl(ti) => {
            let label = format!(
                "{}impl {}{} for {}",
                if ti.is_unsafe { "unsafe " } else { "" },
                if ti.is_negative { "!" } else { "" },
                ti.trait_kind,
                ti.target_type
            );
            let target_span = find_ident_span_in(tokens, &ti.target_type, ti.span);
            index.defs.push(SymbolDef {
                key: SymbolKey::Impl(label.clone()),
                name: label.clone(),
                kind: SymbolKindTag::Impl,
                uri: uri.to_string(),
                name_span: target_span,
                full_span: ti.span,
                container: None,
                detail: label,
                mutable: false,
                is_external,
            });
            let (tkey, tty) = type_key_for_name(&ti.target_type, typed);
            index.occurrences.push(SymbolOccurrence {
                key: tkey,
                name: ti.target_type.clone(),
                uri: uri.to_string(),
                span: target_span,
                is_definition: false,
                inferred_type: Some(tty),
            });
        }
        Item::Function(f) => {
            let name_span = find_ident_span_in(tokens, &f.name, f.span);
            let detail = format_fn_signature(f, typed);
            let key = SymbolKey::Function(f.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: f.name.clone(),
                kind: SymbolKindTag::Function,
                uri: uri.to_string(),
                name_span,
                full_span: f.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: f.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: None,
            });

            visit_generic_params(&f.generics, uri, typed, index);

            let mut scopes: Vec<HashMap<String, (SymbolKey, Option<Type>)>> = vec![HashMap::new()];
            let sig = typed.functions.get(&f.name);

            for (p_idx, param) in f.params.iter().enumerate() {
                let p_name_span = find_ident_span_in(tokens, &param.name, param.span);
                let p_ty = sig
                    .and_then(|s| s.params.get(p_idx))
                    .map(|(_, _, t)| t.clone());
                let p_key = SymbolKey::Param {
                    uri: uri.to_string(),
                    fn_name: f.name.clone(),
                    def_offset: p_name_span.start,
                };
                let mut_kw = if param.mutable { "mut " } else { "" };
                let detail = format!(
                    "param {}{}: {}",
                    mut_kw,
                    param.name,
                    p_ty.as_ref()
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| format_type_expr(&param.ty))
                );
                index.defs.push(SymbolDef {
                    key: p_key.clone(),
                    name: param.name.clone(),
                    kind: SymbolKindTag::Param,
                    uri: uri.to_string(),
                    name_span: p_name_span,
                    full_span: param.span,
                    container: Some(f.name.clone()),
                    detail,
                    mutable: param.mutable,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: p_key.clone(),
                    name: param.name.clone(),
                    uri: uri.to_string(),
                    span: p_name_span,
                    is_definition: true,
                    inferred_type: p_ty.clone(),
                });
                index.local_bindings.push(LocalVarBinding {
                    name: param.name.clone(),
                    key: p_key.clone(),
                    ty: p_ty.clone(),
                    mutable: param.mutable,
                    def_span: p_name_span,
                    scope_span: f.body.span,
                });
                scopes[0].insert(param.name.clone(), (p_key, p_ty));
                visit_type_expr(&param.ty, uri, typed, index);
            }

            if let Some(rt) = &f.return_type {
                visit_type_expr(rt, uri, typed, index);
            }
            for fail_ty in &f.fails {
                visit_type_expr(fail_ty, uri, typed, index);
            }

            visit_block(
                &f.body,
                uri,
                &f.name,
                tokens,
                typed,
                is_external,
                &mut scopes,
                index,
            );
        }
        Item::ExternFn(ef) => {
            let name_span = find_ident_span_in(tokens, &ef.name, ef.span);
            let params: Vec<String> = ef.params.iter().map(format_param).collect();
            let detail = match &ef.return_type {
                Some(rt) => format!(
                    "extern \"{}\" fn {}({}) -> {}",
                    ef.abi,
                    ef.name,
                    params.join(", "),
                    format_type_expr(rt)
                ),
                None => format!("extern \"{}\" fn {}({})", ef.abi, ef.name, params.join(", ")),
            };
            let key = SymbolKey::Function(ef.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: ef.name.clone(),
                kind: SymbolKindTag::Function,
                uri: uri.to_string(),
                name_span,
                full_span: ef.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: ef.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: None,
            });
            for param in &ef.params {
                visit_type_expr(&param.ty, uri, typed, index);
            }
            if let Some(rt) = &ef.return_type {
                visit_type_expr(rt, uri, typed, index);
            }
        }
        Item::Static(st) => {
            let name_span = find_ident_span_in(tokens, &st.name, st.span);
            let ty = typed.statics.get(&st.name).map(|s| s.ty.clone());
            let detail = format!(
                "static {}{}: {}",
                if st.mutable { "mut " } else { "" },
                st.name,
                ty.as_ref()
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| format_type_expr(&st.ty))
            );
            let key = SymbolKey::Static(st.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: st.name.clone(),
                kind: SymbolKindTag::Static,
                uri: uri.to_string(),
                name_span,
                full_span: st.span,
                container: None,
                detail,
                mutable: st.mutable,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: st.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: ty,
            });
            visit_type_expr(&st.ty, uri, typed, index);
            let scopes = vec![HashMap::new()];
            visit_expr(&st.init, uri, tokens, typed, &scopes, index);
        }
        Item::Const(c) => {
            index_const_def(c, None, uri, tokens, typed, is_external, index);
        }
        Item::TypeAlias(ta) => {
            let name_span = find_ident_span_in(tokens, &ta.name, ta.span);
            let detail = format!("type {} = {}", ta.name, format_type_expr(&ta.ty));
            let key = SymbolKey::TypeAlias(ta.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: ta.name.clone(),
                kind: SymbolKindTag::TypeAlias,
                uri: uri.to_string(),
                name_span,
                full_span: ta.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: ta.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: None,
            });
            visit_generic_params(&ta.generics, uri, typed, index);
            visit_type_expr(&ta.ty, uri, typed, index);
        }
        Item::Effect(ef) => {
            let name_span = find_ident_span_in(tokens, &ef.name, ef.span);
            let ops_desc: Vec<String> = ef
                .operations
                .iter()
                .map(|op| format!("    {};", format_fn_sig_def(op, None)))
                .collect();
            let detail = if ops_desc.is_empty() {
                format!("effect {} {{}}", ef.name)
            } else {
                format!("effect {} {{\n{}\n}}", ef.name, ops_desc.join("\n"))
            };
            let key = SymbolKey::Effect(ef.name.clone());
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: ef.name.clone(),
                kind: SymbolKindTag::Effect,
                uri: uri.to_string(),
                name_span,
                full_span: ef.span,
                container: None,
                detail,
                mutable: false,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key,
                name: ef.name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: None,
            });
            visit_generic_params(&ef.generics, uri, typed, index);
            for op in &ef.operations {
                let op_span = find_ident_span_in(tokens, &op.name, op.span);
                let op_key = SymbolKey::EffectOp {
                    effect_name: ef.name.clone(),
                    op_name: op.name.clone(),
                };
                index.defs.push(SymbolDef {
                    key: op_key.clone(),
                    name: op.name.clone(),
                    kind: SymbolKindTag::Method,
                    uri: uri.to_string(),
                    name_span: op_span,
                    full_span: op.span,
                    container: Some(ef.name.clone()),
                    detail: format_fn_sig_def(op, Some(&ef.name)),
                    mutable: false,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: op_key,
                    name: op.name.clone(),
                    uri: uri.to_string(),
                    span: op_span,
                    is_definition: true,
                    inferred_type: None,
                });
                for p in &op.params {
                    visit_type_expr(&p.ty, uri, typed, index);
                }
                if let Some(rt) = &op.return_type {
                    visit_type_expr(rt, uri, typed, index);
                }
            }
        }
    }
}

fn index_const_def(
    c: &ConstDef,
    container: Option<&str>,
    uri: &str,
    tokens: &[Token],
    typed: &TypedProgram,
    is_external: bool,
    index: &mut FileIndex,
) {
    let name_span = find_ident_span_in(tokens, &c.name, c.span);
    let ty = typed.statics.get(&c.name).map(|s| s.ty.clone());
    let detail = format!(
        "const {}: {}",
        c.name,
        ty.as_ref()
            .map(|t| t.to_string())
            .unwrap_or_else(|| format_type_expr(&c.ty))
    );
    let key = SymbolKey::Const(c.name.clone());
    index.defs.push(SymbolDef {
        key: key.clone(),
        name: c.name.clone(),
        kind: SymbolKindTag::Const,
        uri: uri.to_string(),
        name_span,
        full_span: c.span,
        container: container.map(str::to_string),
        detail,
        mutable: false,
        is_external,
    });
    index.occurrences.push(SymbolOccurrence {
        key,
        name: c.name.clone(),
        uri: uri.to_string(),
        span: name_span,
        is_definition: true,
        inferred_type: ty,
    });
    visit_type_expr(&c.ty, uri, typed, index);
    let scopes = vec![HashMap::new()];
    visit_expr(&c.init, uri, tokens, typed, &scopes, index);
}

fn visit_generic_params(
    generics: &[GenericParam],
    uri: &str,
    typed: &TypedProgram,
    index: &mut FileIndex,
) {
    for gp in generics {
        if let GenericParam::Const { ty, .. } = gp {
            visit_type_expr(ty, uri, typed, index);
        }
    }
}

fn visit_type_expr(ty: &TypeExpr, uri: &str, typed: &TypedProgram, index: &mut FileIndex) {
    match &ty.kind {
        TypeExprKind::Named(name) => {
            if !ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                let (key, resolved_ty) = type_key_for_name(name, typed);
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: ty.span,
                    is_definition: false,
                    inferred_type: Some(resolved_ty),
                });
            }
        }
        TypeExprKind::Path(segs) => {
            if let Some(last) = segs.last() {
                if !ALL_PRIMITIVE_TYPES.contains(&last.as_str()) {
                    let (key, resolved_ty) = type_key_for_name(last, typed);
                    index.occurrences.push(SymbolOccurrence {
                        key,
                        name: last.clone(),
                        uri: uri.to_string(),
                        span: ty.span,
                        is_definition: false,
                        inferred_type: Some(resolved_ty),
                    });
                }
            }
        }
        TypeExprKind::Generic { name, args } => {
            if !ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                let (key, resolved_ty) = type_key_for_name(name, typed);
                // Restrict the base name span to the prefix before `<` so generic args don't overlap
                let name_end = (ty.span.start + name.len()).min(ty.span.end);
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: Span::new(ty.span.start, name_end),
                    is_definition: false,
                    inferred_type: Some(resolved_ty),
                });
            }
            for arg in args {
                if let TypeArg::Type(t) = arg {
                    visit_type_expr(t, uri, typed, index);
                }
            }
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner)
        | TypeExprKind::Slice(inner) => {
            visit_type_expr(inner, uri, typed, index);
        }
        TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
            visit_type_expr(elem, uri, typed, index);
        }
        TypeExprKind::Tuple(elems) => {
            for e in elems {
                visit_type_expr(e, uri, typed, index);
            }
        }
        TypeExprKind::FnPtr { params, ret, .. } => {
            for p in params {
                visit_type_expr(p, uri, typed, index);
            }
            if let Some(r) = ret {
                visit_type_expr(r, uri, typed, index);
            }
        }
        TypeExprKind::Unit | TypeExprKind::Error => {}
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_pattern(
    pat: &Pattern,
    uri: &str,
    fn_name: &str,
    scope_span: Span,
    tokens: &[Token],
    typed: &TypedProgram,
    is_external: bool,
    scopes: &mut Vec<HashMap<String, (SymbolKey, Option<Type>)>>,
    index: &mut FileIndex,
) {
    match &pat.kind {
        PatternKind::Binding { name, mutable } => {
            if name == "_" {
                return;
            }
            let name_span = find_ident_span_in(tokens, name, pat.span);
            let key = SymbolKey::Local {
                uri: uri.to_string(),
                fn_name: fn_name.to_string(),
                def_offset: name_span.start,
            };
            let mut_kw = if *mutable { "mut " } else { "" };
            index.defs.push(SymbolDef {
                key: key.clone(),
                name: name.clone(),
                kind: SymbolKindTag::Local,
                uri: uri.to_string(),
                name_span,
                full_span: pat.span,
                container: Some(fn_name.to_string()),
                detail: format!("let {}{}", mut_kw, name),
                mutable: *mutable,
                is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key: key.clone(),
                name: name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                inferred_type: None,
            });
            index.local_bindings.push(LocalVarBinding {
                name: name.clone(),
                key: key.clone(),
                ty: None,
                mutable: *mutable,
                def_span: name_span,
                scope_span,
            });
            if let Some(top) = scopes.last_mut() {
                top.insert(name.clone(), (key, None));
            }
        }
        PatternKind::Or(pats) | PatternKind::Tuple(pats) | PatternKind::Slice(pats) => {
            for p in pats {
                visit_pattern(
                    p,
                    uri,
                    fn_name,
                    scope_span,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
            }
        }
        PatternKind::Path(segs) => {
            record_enum_path_occurrences(segs, pat.span, uri, tokens, typed, index);
        }
        PatternKind::TupleVariant { path, fields } => {
            record_enum_path_occurrences(path, pat.span, uri, tokens, typed, index);
            for f in fields {
                visit_pattern(
                    f,
                    uri,
                    fn_name,
                    scope_span,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
            }
        }
        PatternKind::StructVariant { path, fields, .. } => {
            record_enum_path_occurrences(path, pat.span, uri, tokens, typed, index);
            for (_, opt_p) in fields {
                if let Some(p) = opt_p {
                    visit_pattern(
                        p,
                        uri,
                        fn_name,
                        scope_span,
                        tokens,
                        typed,
                        is_external,
                        scopes,
                        index,
                    );
                }
            }
        }
        PatternKind::Wildcard
        | PatternKind::IntLit(_)
        | PatternKind::FloatLit(_)
        | PatternKind::CharLit(_)
        | PatternKind::StringLit(_)
        | PatternKind::BoolLit(_)
        | PatternKind::Range { .. } => {}
    }
}

fn record_enum_path_occurrences(
    segs: &[String],
    span: Span,
    uri: &str,
    tokens: &[Token],
    typed: &TypedProgram,
    index: &mut FileIndex,
) {
    if segs.len() >= 2 {
        let enum_name = &segs[segs.len() - 2];
        let variant_name = &segs[segs.len() - 1];
        if typed.enums.contains_key(enum_name) {
            let enum_span = find_ident_span_in(tokens, enum_name, span);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Enum(enum_name.clone()),
                name: enum_name.clone(),
                uri: uri.to_string(),
                span: enum_span,
                is_definition: false,
                inferred_type: Some(Type::Enum(enum_name.clone())),
            });
            let var_search = Span::new(enum_span.end, span.end.max(enum_span.end));
            let var_span = find_ident_span_in(tokens, variant_name, var_search);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::EnumVariant {
                    enum_name: enum_name.clone(),
                    variant_name: variant_name.clone(),
                },
                name: variant_name.clone(),
                uri: uri.to_string(),
                span: var_span,
                is_definition: false,
                inferred_type: Some(Type::Enum(enum_name.clone())),
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_block(
    block: &Block,
    uri: &str,
    fn_name: &str,
    tokens: &[Token],
    typed: &TypedProgram,
    is_external: bool,
    scopes: &mut Vec<HashMap<String, (SymbolKey, Option<Type>)>>,
    index: &mut FileIndex,
) {
    scopes.push(HashMap::new());
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                ty,
                init,
            } => {
                // Visit initializer BEFORE inserting new binding so `let x = x + 1;` resolves outer `x`!
                visit_expr(init, uri, tokens, typed, scopes, index);
                if let Some(t) = ty {
                    visit_type_expr(t, uri, typed, index);
                }
                let name_span = find_ident_span_in(
                    tokens,
                    name,
                    Span::new(stmt.span.start, init.span.start.max(stmt.span.start)),
                );
                let inferred = typed.expr_types.get(&init.key()).cloned();
                let key = SymbolKey::Local {
                    uri: uri.to_string(),
                    fn_name: fn_name.to_string(),
                    def_offset: name_span.start,
                };
                let mut_kw = if *mutable { "mut " } else { "" };
                let ty_str = inferred
                    .as_ref()
                    .map(|t| t.to_string())
                    .or_else(|| ty.as_ref().map(format_type_expr))
                    .unwrap_or_else(|| "{unknown}".to_string());
                index.defs.push(SymbolDef {
                    key: key.clone(),
                    name: name.clone(),
                    kind: SymbolKindTag::Local,
                    uri: uri.to_string(),
                    name_span,
                    full_span: stmt.span,
                    container: Some(fn_name.to_string()),
                    detail: format!("let {}{}: {}", mut_kw, name, ty_str),
                    mutable: *mutable,
                    is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: key.clone(),
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: name_span,
                    is_definition: true,
                    inferred_type: inferred.clone(),
                });
                index.local_bindings.push(LocalVarBinding {
                    name: name.clone(),
                    key: key.clone(),
                    ty: inferred.clone(),
                    mutable: *mutable,
                    def_span: name_span,
                    scope_span: block.span,
                });
                if let Some(top) = scopes.last_mut() {
                    top.insert(name.clone(), (key, inferred));
                }
            }
            StmtKind::LetPat { pat, ty, init } => {
                visit_expr(init, uri, tokens, typed, scopes, index);
                if let Some(t) = ty {
                    visit_type_expr(t, uri, typed, index);
                }
                visit_pattern(
                    pat,
                    uri,
                    fn_name,
                    block.span,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
            }
            StmtKind::Assign { target, value } => {
                visit_expr(target, uri, tokens, typed, scopes, index);
                visit_expr(value, uri, tokens, typed, scopes, index);
            }
            StmtKind::Expr(e) => {
                visit_expr(e, uri, tokens, typed, scopes, index);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                visit_expr(cond, uri, tokens, typed, scopes, index);
                visit_block(
                    then_block,
                    uri,
                    fn_name,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
                if let Some(eb) = else_block {
                    visit_block(
                        eb,
                        uri,
                        fn_name,
                        tokens,
                        typed,
                        is_external,
                        scopes,
                        index,
                    );
                }
            }
            StmtKind::While { cond, body } => {
                visit_expr(cond, uri, tokens, typed, scopes, index);
                visit_block(
                    body,
                    uri,
                    fn_name,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
            }
            StmtKind::For { pat, iter, body } => {
                visit_expr(iter, uri, tokens, typed, scopes, index);
                scopes.push(HashMap::new());
                visit_pattern(
                    pat,
                    uri,
                    fn_name,
                    body.span,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
                visit_block(
                    body,
                    uri,
                    fn_name,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
                scopes.pop();
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                visit_block(
                    body,
                    uri,
                    fn_name,
                    tokens,
                    typed,
                    is_external,
                    scopes,
                    index,
                );
            }
            StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
                if let Some(e) = opt {
                    visit_expr(e, uri, tokens, typed, scopes, index);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }
    if let Some(tail) = &block.tail_expr {
        visit_expr(tail, uri, tokens, typed, scopes, index);
    }
    scopes.pop();
}

fn lookup_local(
    scopes: &[HashMap<String, (SymbolKey, Option<Type>)>],
    name: &str,
) -> Option<(SymbolKey, Option<Type>)> {
    for scope in scopes.iter().rev() {
        if let Some(entry) = scope.get(name) {
            return Some(entry.clone());
        }
    }
    None
}

fn visit_expr(
    expr: &Expr,
    uri: &str,
    tokens: &[Token],
    typed: &TypedProgram,
    scopes: &[HashMap<String, (SymbolKey, Option<Type>)>],
    index: &mut FileIndex,
) {
    let expr_ty = typed.expr_types.get(&expr.key()).cloned();
    match &expr.kind {
        ExprKind::Ident(name) => {
            if let Some((key, var_ty)) = lookup_local(scopes, name) {
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    inferred_type: expr_ty.or(var_ty),
                });
            } else if typed.functions.contains_key(name) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Function(name.clone()),
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    inferred_type: expr_ty,
                });
            } else if typed.structs.contains_key(name) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Struct(name.clone()),
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    inferred_type: Some(Type::Struct(name.clone())),
                });
            } else if typed.enums.contains_key(name) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Enum(name.clone()),
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    inferred_type: Some(Type::Enum(name.clone())),
                });
            } else if typed.statics.contains_key(name) {
                let key = if index
                    .defs
                    .iter()
                    .any(|d| d.kind == SymbolKindTag::Const && d.name == *name)
                {
                    SymbolKey::Const(name.clone())
                } else {
                    SymbolKey::Static(name.clone())
                };
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    inferred_type: expr_ty.or_else(|| typed.statics.get(name).map(|s| s.ty.clone())),
                });
            }
        }
        ExprKind::PathExpr(segs) => {
            if segs.len() >= 2 && typed.enums.contains_key(&segs[segs.len() - 2]) {
                record_enum_path_occurrences(segs, expr.span, uri, tokens, typed, index);
            } else if let Some(last) = segs.last() {
                let last_span = find_last_ident_span_in(tokens, last, expr.span);
                if typed.functions.contains_key(last) {
                    index.occurrences.push(SymbolOccurrence {
                        key: SymbolKey::Function(last.clone()),
                        name: last.clone(),
                        uri: uri.to_string(),
                        span: last_span,
                        is_definition: false,
                        inferred_type: expr_ty,
                    });
                } else if typed.statics.contains_key(last) {
                    index.occurrences.push(SymbolOccurrence {
                        key: SymbolKey::Const(last.clone()),
                        name: last.clone(),
                        uri: uri.to_string(),
                        span: last_span,
                        is_definition: false,
                        inferred_type: expr_ty,
                    });
                }
            }
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Move(inner)
        | ExprKind::MutArg(inner)
        | ExprKind::Deref(inner)
        | ExprKind::TryOp(inner)
        | ExprKind::Await(inner) => {
            visit_expr(inner, uri, tokens, typed, scopes, index);
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            visit_expr(lhs, uri, tokens, typed, scopes, index);
            visit_expr(rhs, uri, tokens, typed, scopes, index);
        }
        ExprKind::Range { start, end, .. } => {
            visit_expr(start, uri, tokens, typed, scopes, index);
            visit_expr(end, uri, tokens, typed, scopes, index);
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            let callee_span = find_ident_span_in(tokens, callee, expr.span);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Function(callee.clone()),
                name: callee.clone(),
                uri: uri.to_string(),
                span: callee_span,
                is_definition: false,
                inferred_type: expr_ty,
            });
            for ta in type_args {
                visit_type_expr(ta, uri, typed, index);
            }
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            visit_expr(callee, uri, tokens, typed, scopes, index);
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            visit_expr(receiver, uri, tokens, typed, scopes, index);
            let method_search = Span::new(receiver.span.end, expr.span.end.max(receiver.span.end));
            let method_span = find_ident_span_in(tokens, method, method_search);
            let recv_type_name = typed
                .expr_types
                .get(&receiver.key())
                .and_then(unwrap_struct_name)
                .map(str::to_string)
                .or_else(|| {
                    // Fallback when receiver is a local identifier whose type is in scope
                    if let ExprKind::Ident(ref rname) = receiver.kind {
                        lookup_local(scopes, rname)
                            .and_then(|(_, ty)| ty)
                            .and_then(|t| unwrap_struct_name(&t).map(str::to_string))
                    } else {
                        None
                    }
                });
            if let Some(tname) = recv_type_name {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Method {
                        type_name: tname,
                        method_name: method.clone(),
                    },
                    name: method.clone(),
                    uri: uri.to_string(),
                    span: method_span,
                    is_definition: false,
                    inferred_type: expr_ty,
                });
            }
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::PathCall {
            path,
            type_args,
            args,
        } => {
            for ta in type_args {
                if let TypeArg::Type(t) = ta {
                    visit_type_expr(t, uri, typed, index);
                }
            }
            if path.len() >= 2 {
                let head = &path[path.len() - 2];
                let tail = &path[path.len() - 1];
                if typed.enums.contains_key(head) {
                    record_enum_path_occurrences(path, expr.span, uri, tokens, typed, index);
                } else {
                    let head_span = find_ident_span_in(tokens, head, expr.span);
                    let is_struct = typed.structs.contains_key(head);
                    let is_type_head = is_struct
                        || ALL_PRIMITIVE_TYPES.contains(&head.as_str())
                        || matches!(
                            head.as_str(),
                            "Self"
                                | "Vec"
                                | "Map"
                                | "Set"
                                | "HashMap"
                                | "String"
                                | "Box"
                                | "Channel"
                                | "Mutex"
                                | "Atomic"
                                | "File"
                        );
                    if is_struct {
                        index.occurrences.push(SymbolOccurrence {
                            key: SymbolKey::Struct(head.clone()),
                            name: head.clone(),
                            uri: uri.to_string(),
                            span: head_span,
                            is_definition: false,
                            inferred_type: Some(Type::Struct(head.clone())),
                        });
                    } else if !is_type_head {
                        let module_prefix = path[..path.len() - 1].join("::");
                        let mod_key = index
                            .occurrences
                            .iter()
                            .find_map(|o| match &o.key {
                                SymbolKey::Module(target)
                                    if o.name == module_prefix || o.name == *head =>
                                {
                                    Some(SymbolKey::Module(target.clone()))
                                }
                                _ => None,
                            });
                        if let Some(key) = mod_key {
                            index.occurrences.push(SymbolOccurrence {
                                key,
                                name: head.clone(),
                                uri: uri.to_string(),
                                span: head_span,
                                is_definition: false,
                                inferred_type: None,
                            });
                        }
                    }
                    let tail_search = Span::new(head_span.end, expr.span.end.max(head_span.end));
                    let tail_span = find_ident_span_in(tokens, tail, tail_search);
                    let tail_key = if is_type_head {
                        SymbolKey::Method {
                            type_name: head.clone(),
                            method_name: tail.clone(),
                        }
                    } else {
                        SymbolKey::Function(tail.clone())
                    };
                    index.occurrences.push(SymbolOccurrence {
                        key: tail_key,
                        name: tail.clone(),
                        uri: uri.to_string(),
                        span: tail_span,
                        is_definition: false,
                        inferred_type: expr_ty,
                    });
                }
            }
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::StructLit {
            name,
            type_args,
            fields,
        } => {
            let name_span = find_ident_span_in(tokens, name, expr.span);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Struct(name.clone()),
                name: name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: false,
                inferred_type: Some(Type::Struct(name.clone())),
            });
            for ta in type_args {
                visit_type_expr(ta, uri, typed, index);
            }
            let mut cursor = name_span.end;
            for (fname, fval) in fields {
                let search_span = Span::new(cursor, fval.span.start.max(cursor));
                let fspan = find_ident_span_in(tokens, fname, search_span);
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Field {
                        struct_name: name.clone(),
                        field_name: fname.clone(),
                    },
                    name: fname.clone(),
                    uri: uri.to_string(),
                    span: fspan,
                    is_definition: false,
                    inferred_type: typed.expr_types.get(&fval.key()).cloned(),
                });
                visit_expr(fval, uri, tokens, typed, scopes, index);
                cursor = fval.span.end;
            }
        }
        ExprKind::EnumVariant {
            enum_name,
            variant,
            fields,
        } => {
            if let Some(en) = enum_name {
                let enum_span = find_ident_span_in(tokens, en, expr.span);
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Enum(en.clone()),
                    name: en.clone(),
                    uri: uri.to_string(),
                    span: enum_span,
                    is_definition: false,
                    inferred_type: Some(Type::Enum(en.clone())),
                });
                let var_search = Span::new(enum_span.end, expr.span.end.max(enum_span.end));
                let var_span = find_ident_span_in(tokens, variant, var_search);
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::EnumVariant {
                        enum_name: en.clone(),
                        variant_name: variant.clone(),
                    },
                    name: variant.clone(),
                    uri: uri.to_string(),
                    span: var_span,
                    is_definition: false,
                    inferred_type: expr_ty.or_else(|| Some(Type::Enum(en.clone()))),
                });
            }
            match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for e in es {
                        visit_expr(e, uri, tokens, typed, scopes, index);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, e) in fs {
                        visit_expr(e, uri, tokens, typed, scopes, index);
                    }
                }
            }
        }
        ExprKind::FieldAccess { base, field } => {
            visit_expr(base, uri, tokens, typed, scopes, index);
            let field_search = Span::new(base.span.end, expr.span.end);
            let fspan = find_last_ident_span_in(tokens, field, field_search);
            let struct_name = typed
                .expr_types
                .get(&base.key())
                .and_then(unwrap_struct_name)
                .map(str::to_string)
                .or_else(|| {
                    if let ExprKind::Ident(ref rname) = base.kind {
                        lookup_local(scopes, rname)
                            .and_then(|(_, ty)| ty)
                            .and_then(|t| unwrap_struct_name(&t).map(str::to_string))
                    } else {
                        None
                    }
                });
            if let Some(sname) = struct_name {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Field {
                        struct_name: sname,
                        field_name: field.clone(),
                    },
                    name: field.clone(),
                    uri: uri.to_string(),
                    span: fspan,
                    is_definition: false,
                    inferred_type: expr_ty,
                });
            }
        }
        ExprKind::Tuple(elems) | ExprKind::ArrayLit(elems) => {
            for e in elems {
                visit_expr(e, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::TupleIndex { base, .. } => {
            visit_expr(base, uri, tokens, typed, scopes, index);
        }
        ExprKind::ArrayRepeat { value, .. } => {
            visit_expr(value, uri, tokens, typed, scopes, index);
        }
        ExprKind::Index { base, index: idx } => {
            visit_expr(base, uri, tokens, typed, scopes, index);
            visit_expr(idx, uri, tokens, typed, scopes, index);
        }
        ExprKind::Cast { expr: inner, ty } => {
            visit_expr(inner, uri, tokens, typed, scopes, index);
            visit_type_expr(ty, uri, typed, index);
        }
        ExprKind::SimdAssociatedCall { ty, args, .. } => {
            visit_type_expr(ty, uri, typed, index);
            for arg in args {
                visit_expr(arg, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::StringInterp { exprs, .. } => {
            for e in exprs {
                visit_expr(e, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::Closure { params, body } => {
            let mut inner_scopes = scopes.to_vec();
            let mut closure_scope = HashMap::new();
            for (pname, pty) in params {
                if let Some(t) = pty {
                    visit_type_expr(t, uri, typed, index);
                }
                let p_span = find_ident_span_in(tokens, pname, expr.span);
                let p_key = SymbolKey::Param {
                    uri: uri.to_string(),
                    fn_name: "<closure>".to_string(),
                    def_offset: p_span.start,
                };
                closure_scope.insert(pname.clone(), (p_key, None));
            }
            inner_scopes.push(closure_scope);
            visit_expr(body, uri, tokens, typed, &inner_scopes, index);
        }
        ExprKind::Match { scrutinee, arms } => {
            visit_expr(scrutinee, uri, tokens, typed, scopes, index);
            for arm in arms {
                let mut inner_scopes = scopes.to_vec();
                inner_scopes.push(HashMap::new());
                visit_pattern(
                    &arm.pat,
                    uri,
                    "",
                    arm.span,
                    tokens,
                    typed,
                    false,
                    &mut inner_scopes,
                    index,
                );
                if let Some(g) = &arm.guard {
                    visit_expr(g, uri, tokens, typed, &inner_scopes, index);
                }
                visit_expr(&arm.body, uri, tokens, typed, &inner_scopes, index);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            visit_expr(cond, uri, tokens, typed, scopes, index);
            let mut inner_scopes = scopes.to_vec();
            visit_block(
                then_block,
                uri,
                "",
                tokens,
                typed,
                false,
                &mut inner_scopes,
                index,
            );
            if let Some(eb) = else_branch {
                visit_expr(eb, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::LoopExpr(block) | ExprKind::BlockExpr(block) | ExprKind::UnsafeBlock(block) => {
            let mut inner_scopes = scopes.to_vec();
            visit_block(
                block,
                uri,
                "",
                tokens,
                typed,
                false,
                &mut inner_scopes,
                index,
            );
        }
        ExprKind::TryCatch {
            try_block,
            catch_pat,
            catch_block,
        } => {
            let mut inner_scopes = scopes.to_vec();
            visit_block(
                try_block,
                uri,
                "",
                tokens,
                typed,
                false,
                &mut inner_scopes,
                index,
            );
            let mut catch_scopes = scopes.to_vec();
            catch_scopes.push(HashMap::new());
            visit_pattern(
                catch_pat,
                uri,
                "",
                catch_block.span,
                tokens,
                typed,
                false,
                &mut catch_scopes,
                index,
            );
            visit_block(
                catch_block,
                uri,
                "",
                tokens,
                typed,
                false,
                &mut catch_scopes,
                index,
            );
        }
        ExprKind::Provide { bindings, body } => {
            for (_, e) in bindings {
                visit_expr(e, uri, tokens, typed, scopes, index);
            }
            let mut inner_scopes = scopes.to_vec();
            visit_block(
                body,
                uri,
                "",
                tokens,
                typed,
                false,
                &mut inner_scopes,
                index,
            );
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Error => {}
    }
}

/// Computes LSP `FoldingRange`s for AST blocks/items and multi-line comment regions.
pub fn compute_folding_ranges(
    text: &str,
    line_index: &LineIndex,
    program: &Program,
) -> Vec<FoldingRange> {
    let mut ranges = Vec::new();

    let push_span = |ranges: &mut Vec<FoldingRange>, span: Span, kind: Option<&str>| {
        let start: Position = line_index.offset_to_position(text, span.start);
        let end: Position = line_index.offset_to_position(text, span.end);
        if end.line > start.line {
            ranges.push(FoldingRange {
                start_line: start.line,
                start_character: None,
                end_line: end.line,
                end_character: None,
                kind: kind.map(str::to_string),
            });
        }
    };

    fn walk_block(
        block: &Block,
        text: &str,
        line_index: &LineIndex,
        ranges: &mut Vec<FoldingRange>,
    ) {
        let start = line_index.offset_to_position(text, block.span.start);
        let end = line_index.offset_to_position(text, block.span.end);
        if end.line > start.line {
            ranges.push(FoldingRange {
                start_line: start.line,
                start_character: None,
                end_line: end.line,
                end_character: None,
                kind: Some("region".to_string()),
            });
        }
        for stmt in &block.stmts {
            match &stmt.kind {
                StmtKind::If {
                    then_block,
                    else_block,
                    ..
                } => {
                    walk_block(then_block, text, line_index, ranges);
                    if let Some(eb) = else_block {
                        walk_block(eb, text, line_index, ranges);
                    }
                }
                StmtKind::While { body, .. }
                | StmtKind::For { body, .. }
                | StmtKind::Loop { body }
                | StmtKind::Scope { body } => {
                    walk_block(body, text, line_index, ranges);
                }
                _ => {}
            }
        }
    }

    // Group consecutive imports
    let mut import_start: Option<u32> = None;
    let mut import_end: u32 = 0;

    for item in &program.items {
        match item {
            Item::Import(imp) => {
                let s = line_index.offset_to_position(text, imp.span.start).line;
                let e = line_index.offset_to_position(text, imp.span.end).line;
                match import_start {
                    None => {
                        import_start = Some(s);
                        import_end = e;
                    }
                    Some(_) if s <= import_end + 1 => {
                        import_end = e;
                    }
                    Some(st) => {
                        if import_end > st {
                            ranges.push(FoldingRange {
                                start_line: st,
                                start_character: None,
                                end_line: import_end,
                                end_character: None,
                                kind: Some("imports".to_string()),
                            });
                        }
                        import_start = Some(s);
                        import_end = e;
                    }
                }
            }
            Item::Struct(s) => {
                push_span(&mut ranges, s.span, Some("region"));
            }
            Item::Enum(e) => {
                push_span(&mut ranges, e.span, Some("region"));
            }
            Item::Trait(t) => {
                push_span(&mut ranges, t.span, Some("region"));
            }
            Item::Effect(ef) => {
                push_span(&mut ranges, ef.span, Some("region"));
            }
            Item::Impl(imp) => {
                push_span(&mut ranges, imp.span, Some("region"));
                for m in &imp.methods {
                    push_span(&mut ranges, m.span, Some("region"));
                }
            }
            Item::Mod(m) if m.items.is_some() => {
                push_span(&mut ranges, m.span, Some("region"));
            }
            Item::Function(f) => {
                push_span(&mut ranges, f.span, Some("region"));
                for stmt in &f.body.stmts {
                    match &stmt.kind {
                        StmtKind::If {
                            then_block,
                            else_block,
                            ..
                        } => {
                            walk_block(then_block, text, line_index, &mut ranges);
                            if let Some(eb) = else_block {
                                walk_block(eb, text, line_index, &mut ranges);
                            }
                        }
                        StmtKind::While { body, .. }
                        | StmtKind::For { body, .. }
                        | StmtKind::Loop { body }
                        | StmtKind::Scope { body } => {
                            walk_block(body, text, line_index, &mut ranges);
                        }
                        _ => {}
                    }
                }
            }
            Item::ExternFn(_)
            | Item::Static(_)
            | Item::TraitImpl(_)
            | Item::Const(_)
            | Item::Mod(_)
            | Item::TypeAlias(_) => {}
        }
    }
    if let Some(st) = import_start {
        if import_end > st {
            ranges.push(FoldingRange {
                start_line: st,
                start_character: None,
                end_line: import_end,
                end_character: None,
                kind: Some("imports".to_string()),
            });
        }
    }

    // Consecutive `//` line comments
    let mut comment_run_start: Option<u32> = None;
    let mut comment_run_end: u32 = 0;
    for (line_idx, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            let l = line_idx as u32;
            match comment_run_start {
                None => {
                    comment_run_start = Some(l);
                    comment_run_end = l;
                }
                Some(_) if l == comment_run_end + 1 => {
                    comment_run_end = l;
                }
                Some(st) => {
                    if comment_run_end > st {
                        ranges.push(FoldingRange {
                            start_line: st,
                            start_character: None,
                            end_line: comment_run_end,
                            end_character: None,
                            kind: Some("comment".to_string()),
                        });
                    }
                    comment_run_start = Some(l);
                    comment_run_end = l;
                }
            }
        } else if let Some(st) = comment_run_start.take() {
            if comment_run_end > st {
                ranges.push(FoldingRange {
                    start_line: st,
                    start_character: None,
                    end_line: comment_run_end,
                    end_character: None,
                    kind: Some("comment".to_string()),
                });
            }
        }
    }
    if let Some(st) = comment_run_start {
        if comment_run_end > st {
            ranges.push(FoldingRange {
                start_line: st,
                start_character: None,
                end_line: comment_run_end,
                end_character: None,
                kind: Some("comment".to_string()),
            });
        }
    }

    ranges.sort_by_key(|r| (r.start_line, r.end_line));
    ranges.dedup();
    ranges
}
