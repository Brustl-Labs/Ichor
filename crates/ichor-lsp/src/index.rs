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
    "fn", "struct", "import", "let", "mut", "if", "else", "while", "return", "break", "continue",
    "true", "false", "as",
];

pub const ALL_PRIMITIVE_TYPES: &[&str] = &["i64", "i32", "u64", "f64", "bool", "Box"];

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
    if ALL_KEYWORDS.contains(&name) || ALL_PRIMITIVE_TYPES.contains(&name) || builtin_signature(name).is_some() {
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

/// Unwraps references and `Box<T>` to find an underlying struct name for field lookup.
pub fn unwrap_struct_name(ty: &Type) -> Option<&str> {
    match ty {
        Type::Struct(s) => Some(s.as_str()),
        Type::Ref { inner, .. } => unwrap_struct_name(inner),
        Type::Box(inner) => unwrap_struct_name(inner),
        _ => None,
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
            .map(|p| {
                if p.mutable {
                    format!("mut {}: {}", p.name, format_type_expr(&p.ty))
                } else {
                    format!("{}: {}", p.name, format_type_expr(&p.ty))
                }
            })
            .collect();
        match &f.return_type {
            Some(rt) => format!("fn {}({}) -> {}", f.name, params.join(", "), format_type_expr(rt)),
            None => format!("fn {}({})", f.name, params.join(", ")),
        }
    }
}

pub fn format_type_expr(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Named(s) => s.clone(),
        TypeExprKind::Unit => "()".to_string(),
        TypeExprKind::Ref { mutable: false, inner } => format!("&{}", format_type_expr(inner)),
        TypeExprKind::Ref { mutable: true, inner } => format!("&mut {}", format_type_expr(inner)),
        TypeExprKind::RawPtr { mutable: false, inner } => {
            format!("*const {}", format_type_expr(inner))
        }
        TypeExprKind::RawPtr { mutable: true, inner } => {
            format!("*mut {}", format_type_expr(inner))
        }
        TypeExprKind::Box(inner) => format!("Box<{}>", format_type_expr(inner)),
        TypeExprKind::Array { elem, len } => format!("[{}; {}]", format_type_expr(elem), len),
        TypeExprKind::Simd { elem, lanes } => format!("Simd<{}, {}>", format_type_expr(elem), lanes),
        TypeExprKind::Generic { name, args } => {
            let formatted: Vec<String> = args.iter().map(format_type_expr).collect();
            format!("{}<{}>", name, formatted.join(", "))
        }
        TypeExprKind::FnPtr { params, ret } => {
            let formatted: Vec<String> = params.iter().map(format_type_expr).collect();
            format!("fn({}) -> {}", formatted.join(", "), format_type_expr(ret))
        }
        TypeExprKind::Error => "<error>".to_string(),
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
        match item {
            Item::Import(imp) => {
                let mod_path = imp.path.join("::");
                let target_uri = resolved_imports.get(&imp.path).cloned();
                let key = SymbolKey::Module(target_uri.unwrap_or_else(|| mod_path.clone()));
                index.occurrences.push(SymbolOccurrence {
                    key: key.clone(),
                    name: mod_path.clone(),
                    uri: uri.to_string(),
                    span: imp.span,
                    is_definition: false,
                    inferred_type: None,
                });
            }
            Item::TraitImpl(_) => {}
            Item::Struct(s) => {
                let name_span = find_ident_span_in(tokens, &s.name, s.span);
                let fields_desc: Vec<String> = s
                    .fields
                    .iter()
                    .map(|f| format!("    {}: {},", f.name, format_type_expr(&f.ty)))
                    .collect();
                let detail = if fields_desc.is_empty() {
                    format!("struct {} {{}}", s.name)
                } else {
                    format!("struct {} {{\n{}\n}}", s.name, fields_desc.join("\n"))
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
                    visit_type_expr(&field.ty, uri, &mut index);
                }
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
                    visit_type_expr(&param.ty, uri, &mut index);
                }

                if let Some(rt) = &f.return_type {
                    visit_type_expr(rt, uri, &mut index);
                }

                visit_block(
                    &f.body,
                    uri,
                    &f.name,
                    tokens,
                    typed,
                    is_external,
                    &mut scopes,
                    &mut index,
                );
            }
            Item::ExternFn(ef) => {
                for param in &ef.params {
                    visit_type_expr(&param.ty, uri, &mut index);
                }
                if let Some(rt) = &ef.return_type {
                    visit_type_expr(rt, uri, &mut index);
                }
            }
            Item::Static(st) => {
                visit_type_expr(&st.ty, uri, &mut index);
            }
            Item::Enum(_) | Item::Trait(_) | Item::Impl(_) | Item::Mod(_) => {}
        }
    }

    index
}

fn visit_type_expr(ty: &TypeExpr, uri: &str, index: &mut FileIndex) {
    match &ty.kind {
        TypeExprKind::Named(name) => {
            if !ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Struct(name.clone()),
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: ty.span,
                    is_definition: false,
                    inferred_type: Some(Type::Struct(name.clone())),
                });
            }
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner) => {
            visit_type_expr(inner, uri, index);
        }
        TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
            visit_type_expr(elem, uri, index);
        }
        TypeExprKind::Generic { args, .. } => {
            for a in args {
                visit_type_expr(a, uri, index);
            }
        }
        TypeExprKind::FnPtr { params, ret } => {
            for p in params {
                visit_type_expr(p, uri, index);
            }
            visit_type_expr(ret, uri, index);
        }
        TypeExprKind::Unit | TypeExprKind::Error => {}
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
                    visit_type_expr(t, uri, index);
                }
                let name_span = find_ident_span_in(tokens, name, Span::new(stmt.span.start, init.span.start.max(stmt.span.start)));
                let inferred = typed.expr_types.get(&init.id).cloned();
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
                visit_block(then_block, uri, fn_name, tokens, typed, is_external, scopes, index);
                if let Some(eb) = else_block {
                    visit_block(eb, uri, fn_name, tokens, typed, is_external, scopes, index);
                }
            }
            StmtKind::While { cond, body } => {
                visit_expr(cond, uri, tokens, typed, scopes, index);
                visit_block(body, uri, fn_name, tokens, typed, is_external, scopes, index);
            }
            StmtKind::Scope { body } => {
                visit_block(body, uri, fn_name, tokens, typed, is_external, scopes, index);
            }
            StmtKind::Return(opt) => {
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
    let expr_ty = typed.expr_types.get(&expr.id).cloned();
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
            }
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Deref(inner)
        | ExprKind::Await(inner) => {
            visit_expr(inner, uri, tokens, typed, scopes, index);
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            visit_expr(lhs, uri, tokens, typed, scopes, index);
            visit_expr(rhs, uri, tokens, typed, scopes, index);
        }
        ExprKind::Call { callee, args, .. } => {
            let callee_span = find_ident_span_in(tokens, callee, expr.span);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Function(callee.clone()),
                name: callee.clone(),
                uri: uri.to_string(),
                span: callee_span,
                is_definition: false,
                inferred_type: expr_ty,
            });
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::StructLit { name, fields, .. } => {
            let name_span = find_ident_span_in(tokens, name, expr.span);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Struct(name.clone()),
                name: name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: false,
                inferred_type: Some(Type::Struct(name.clone())),
            });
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
                    inferred_type: typed.expr_types.get(&fval.id).cloned(),
                });
                visit_expr(fval, uri, tokens, typed, scopes, index);
                cursor = fval.span.end;
            }
        }
        ExprKind::FieldAccess { base, field } => {
            visit_expr(base, uri, tokens, typed, scopes, index);
            let field_search = Span::new(base.span.end, expr.span.end);
            let fspan = find_last_ident_span_in(tokens, field, field_search);
            let struct_name = typed
                .expr_types
                .get(&base.id)
                .and_then(unwrap_struct_name)
                .map(str::to_string);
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
        ExprKind::ArrayLit(elems) => {
            for e in elems {
                visit_expr(e, uri, tokens, typed, scopes, index);
            }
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
            visit_type_expr(ty, uri, index);
        }
        ExprKind::SimdAssociatedCall { ty, args, .. } => {
            visit_type_expr(ty, uri, index);
            for arg in args {
                visit_expr(arg, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::UnsafeBlock(block) | ExprKind::BlockExpr(block) => {
            let mut inner_scopes = scopes.to_vec();
            visit_block(block, uri, "", tokens, typed, false, &mut inner_scopes, index);
        }
        ExprKind::Try(inner) => {
            visit_expr(inner, uri, tokens, typed, scopes, index);
        }
        ExprKind::CallExpr { callee, args } => {
            visit_expr(callee, uri, tokens, typed, scopes, index);
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            visit_expr(receiver, uri, tokens, typed, scopes, index);
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::PathCall { args, .. } => {
            for a in args {
                visit_expr(a, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            ichor_ast::EnumVariantInit::Unit => {}
            ichor_ast::EnumVariantInit::Tuple(es) => {
                for e in es {
                    visit_expr(e, uri, tokens, typed, scopes, index);
                }
            }
            ichor_ast::EnumVariantInit::Struct(fs) => {
                for (_, e) in fs {
                    visit_expr(e, uri, tokens, typed, scopes, index);
                }
            }
        },
        ExprKind::Match { scrutinee, arms } => {
            visit_expr(scrutinee, uri, tokens, typed, scopes, index);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    visit_expr(g, uri, tokens, typed, scopes, index);
                }
                visit_expr(&arm.body, uri, tokens, typed, scopes, index);
            }
        }
        ExprKind::Closure { body, .. } => {
            visit_expr(body, uri, tokens, typed, scopes, index);
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_block,
        } => {
            visit_expr(cond, uri, tokens, typed, scopes, index);
            let mut ts = scopes.to_vec();
            visit_block(then_block, uri, "", tokens, typed, false, &mut ts, index);
            if let Some(eb) = else_block {
                let mut es = scopes.to_vec();
                visit_block(eb, uri, "", tokens, typed, false, &mut es, index);
            }
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Error => {}
    }
}

/// Computes LSP `FoldingRange`s for AST blocks/items and multi-line comment regions.
pub fn compute_folding_ranges(text: &str, line_index: &LineIndex, program: &Program) -> Vec<FoldingRange> {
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
                StmtKind::While { body, .. } | StmtKind::Scope { body } => {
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
                        StmtKind::While { body, .. } | StmtKind::Scope { body } => {
                            walk_block(body, text, line_index, &mut ranges);
                        }
                        _ => {}
                    }
                }
            }
            Item::ExternFn(_)
            | Item::Static(_)
            | Item::TraitImpl(_)
            | Item::Enum(_)
            | Item::Trait(_)
            | Item::Impl(_)
            | Item::Mod(_) => {}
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

    // Consecutive `//` line comments and `/* ... */` block comments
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
