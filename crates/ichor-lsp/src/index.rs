use std::collections::HashMap;

use ichor_ast::*;
use ichor_lexer::{Token, TokenKind};
use ichor_span::Span;
use ichor_typeck::{Type, TypedProgram};

use crate::protocol::{FoldingRange, Position};
use crate::text::LineIndex;

/// Canonical defining scope for non-local symbols in an Ichor workspace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ModuleScope {
    /// Defined inside a specific source file URI, with an optional nested inline `mod` path
    /// (empty for file-root items, e.g. `["inner"]` for `mod inner { ... }`).
    File {
        uri: String,
        mod_path: Vec<String>,
    },
    /// Built-in compiler intrinsic or prelude item (e.g. `println_i64`, `Option`, `Result`).
    Builtin,
    /// Unresolved symbol (e.g. incomplete or invalid buffer); never matches real workspace defs
    /// during rename or cross-module reference search.
    Unresolved,
}

impl ModuleScope {
    pub fn file_root(uri: impl Into<String>) -> Self {
        Self::File {
            uri: uri.into(),
            mod_path: Vec::new(),
        }
    }

    pub fn file_mod(uri: impl Into<String>, mod_path: Vec<String>) -> Self {
        Self::File {
            uri: uri.into(),
            mod_path,
        }
    }

    pub fn uri(&self) -> Option<&str> {
        match self {
            Self::File { uri, .. } => Some(uri.as_str()),
            Self::Builtin | Self::Unresolved => None,
        }
    }

    pub fn mod_path(&self) -> &[String] {
        match self {
            Self::File { mod_path, .. } => mod_path.as_slice(),
            Self::Builtin | Self::Unresolved => &[],
        }
    }

    pub fn is_builtin(&self) -> bool {
        matches!(self, Self::Builtin)
    }

    pub fn is_unresolved(&self) -> bool {
        matches!(self, Self::Unresolved)
    }
}

/// Canonical identity for any symbol in an Ichor workspace.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SymbolKey {
    Function {
        module: ModuleScope,
        name: String,
    },
    Struct {
        module: ModuleScope,
        name: String,
    },
    Enum {
        module: ModuleScope,
        name: String,
    },
    EnumVariant {
        module: ModuleScope,
        enum_name: String,
        variant_name: String,
    },
    Trait {
        module: ModuleScope,
        name: String,
    },
    TraitMethod {
        module: ModuleScope,
        trait_name: String,
        method_name: String,
    },
    Method {
        module: ModuleScope,
        type_name: String,
        method_name: String,
    },
    Impl {
        module: ModuleScope,
        title: String,
    },
    Const {
        module: ModuleScope,
        name: String,
    },
    Static {
        module: ModuleScope,
        name: String,
    },
    TypeAlias {
        module: ModuleScope,
        name: String,
    },
    Effect {
        module: ModuleScope,
        name: String,
    },
    EffectOp {
        module: ModuleScope,
        effect_name: String,
        op_name: String,
    },
    Field {
        module: ModuleScope,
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
    Module {
        target: ModuleScope,
    },
}

impl SymbolKey {
    /// Returns the defining file URI for this symbol, if known.
    pub fn defining_uri(&self) -> Option<&str> {
        match self {
            Self::Local { uri, .. } | Self::Param { uri, .. } => Some(uri.as_str()),
            Self::Module { target } => target.uri(),
            Self::Function { module, .. }
            | Self::Struct { module, .. }
            | Self::Enum { module, .. }
            | Self::EnumVariant { module, .. }
            | Self::Trait { module, .. }
            | Self::TraitMethod { module, .. }
            | Self::Method { module, .. }
            | Self::Impl { module, .. }
            | Self::Const { module, .. }
            | Self::Static { module, .. }
            | Self::TypeAlias { module, .. }
            | Self::Effect { module, .. }
            | Self::EffectOp { module, .. }
            | Self::Field { module, .. } => module.uri(),
        }
    }

    /// Returns the `ModuleScope` for non-local symbols, or `None` for locals/params.
    pub fn module_scope(&self) -> Option<&ModuleScope> {
        match self {
            Self::Local { .. } | Self::Param { .. } => None,
            Self::Module { target } => Some(target),
            Self::Function { module, .. }
            | Self::Struct { module, .. }
            | Self::Enum { module, .. }
            | Self::EnumVariant { module, .. }
            | Self::Trait { module, .. }
            | Self::TraitMethod { module, .. }
            | Self::Method { module, .. }
            | Self::Impl { module, .. }
            | Self::Const { module, .. }
            | Self::Static { module, .. }
            | Self::TypeAlias { module, .. }
            | Self::Effect { module, .. }
            | Self::EffectOp { module, .. }
            | Self::Field { module, .. } => Some(module),
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. } | Self::Param { .. })
    }

    pub fn is_builtin(&self) -> bool {
        self.module_scope().is_some_and(ModuleScope::is_builtin)
    }

    pub fn is_unresolved(&self) -> bool {
        self.module_scope().is_some_and(ModuleScope::is_unresolved)
    }
}

/// Kind of top-level item exported by a file or inline module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportedItemKind {
    Function,
    Struct,
    Enum,
    Trait,
    Const,
    Static,
    TypeAlias,
    Effect,
    InlineMod,
    ExternalMod,
}

/// Lightweight per-module export summary derived purely from AST without typechecking.
#[derive(Debug, Clone, Default)]
pub struct ModuleExports {
    pub items: HashMap<String, ExportedItemKind>,
    pub inline_mods: HashMap<String, ModuleExports>,
}

impl ModuleExports {
    pub fn from_items(items: &[Item]) -> Self {
        let mut exports = Self::default();
        for item in items {
            match item {
                Item::Function(f) => {
                    exports
                        .items
                        .insert(f.name.clone(), ExportedItemKind::Function);
                }
                Item::ExternFn(ef) => {
                    exports
                        .items
                        .insert(ef.name.clone(), ExportedItemKind::Function);
                }
                Item::Struct(s) => {
                    exports
                        .items
                        .insert(s.name.clone(), ExportedItemKind::Struct);
                }
                Item::Enum(e) => {
                    exports.items.insert(e.name.clone(), ExportedItemKind::Enum);
                }
                Item::Trait(t) => {
                    exports
                        .items
                        .insert(t.name.clone(), ExportedItemKind::Trait);
                }
                Item::Const(c) => {
                    exports
                        .items
                        .insert(c.name.clone(), ExportedItemKind::Const);
                }
                Item::Static(st) => {
                    exports
                        .items
                        .insert(st.name.clone(), ExportedItemKind::Static);
                }
                Item::TypeAlias(ta) => {
                    exports
                        .items
                        .insert(ta.name.clone(), ExportedItemKind::TypeAlias);
                }
                Item::Effect(ef) => {
                    exports
                        .items
                        .insert(ef.name.clone(), ExportedItemKind::Effect);
                }
                Item::Mod(m) => {
                    if let Some(sub_items) = &m.items {
                        exports
                            .items
                            .insert(m.name.clone(), ExportedItemKind::InlineMod);
                        exports
                            .inline_mods
                            .insert(m.name.clone(), Self::from_items(sub_items));
                    } else {
                        exports
                            .items
                            .insert(m.name.clone(), ExportedItemKind::ExternalMod);
                    }
                }
                Item::Impl(_) | Item::TraitImpl(_) | Item::Import(_) => {}
            }
        }
        exports
    }

    pub fn lookup_mod(&self, mod_path: &[String]) -> Option<&ModuleExports> {
        let mut cur = self;
        for seg in mod_path {
            cur = cur.inline_mods.get(seg)?;
        }
        Some(cur)
    }
}

/// Cached lightweight per-file export table derived from `ParsedFile`.
#[derive(Debug, Clone)]
pub struct FileExports {
    pub content_hash: u64,
    pub root: ModuleExports,
}

impl FileExports {
    pub fn from_program(content_hash: u64, program: &Program) -> Self {
        Self {
            content_hash,
            root: ModuleExports::from_items(&program.items),
        }
    }

    pub fn lookup_mod(&self, mod_path: &[String]) -> Option<&ModuleExports> {
        self.root.lookup_mod(mod_path)
    }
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
    pub is_alias: bool,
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
    let has_ast_types = f
        .params
        .iter()
        .all(|p| !matches!(p.ty.kind, TypeExprKind::Error));
    if has_ast_types {
        let params: Vec<String> = f.params.iter().map(format_param).collect();
        return match &f.return_type {
            Some(rt) => format!(
                "fn {}({}) -> {}",
                f.name,
                params.join(", "),
                format_type_expr(rt)
            ),
            None => format!("fn {}({})", f.name, params.join(", ")),
        };
    }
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
        let params: Vec<String> = f.params.iter().map(format_param).collect();
        match &f.return_type {
            Some(rt) => format!(
                "fn {}({}) -> {}",
                f.name,
                params.join(", "),
                format_type_expr(rt)
            ),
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

type LocalScopeEntry = (SymbolKey, Option<Type>, Option<ModuleScope>);

#[derive(Debug, Clone)]
struct ImportedItemBinding {
    module: ModuleScope,
    kind: ExportedItemKind,
    original_name: String,
    is_alias: bool,
}

#[derive(Debug, Clone, Default)]
struct ScopeBindings {
    /// Local module names (e.g. `alpha`, `a` from `import alpha as a;`, inline `mod inner`).
    modules: HashMap<String, ModuleScope>,
    /// Explicitly imported symbols (from `use alpha::helper`, `use alpha::helper as h`, `use alpha::{...}`).
    explicit_items: HashMap<String, ImportedItemBinding>,
    /// Modules whose exported items are brought into unqualified scope (`import alpha;`, `use alpha::*;`).
    glob_modules: Vec<ModuleScope>,
}

/// Extracts the logical module name of a `.ichor` file URI (its stem, or parent directory name for `mod.ichor`).
fn module_name_from_uri(uri: &str) -> Option<String> {
    let path = crate::text::uri_to_path(uri)?;
    let stem = path.file_stem()?.to_str()?;
    if stem == "mod" {
        path.parent()?.file_name()?.to_str().map(str::to_string)
    } else {
        Some(stem.to_string())
    }
}

fn symbol_key_for_exported(
    kind: ExportedItemKind,
    module: ModuleScope,
    name: String,
) -> Option<SymbolKey> {
    match kind {
        ExportedItemKind::Function => Some(SymbolKey::Function { module, name }),
        ExportedItemKind::Struct => Some(SymbolKey::Struct { module, name }),
        ExportedItemKind::Enum => Some(SymbolKey::Enum { module, name }),
        ExportedItemKind::Trait => Some(SymbolKey::Trait { module, name }),
        ExportedItemKind::Const => Some(SymbolKey::Const { module, name }),
        ExportedItemKind::Static => Some(SymbolKey::Static { module, name }),
        ExportedItemKind::TypeAlias => Some(SymbolKey::TypeAlias { module, name }),
        ExportedItemKind::Effect => Some(SymbolKey::Effect { module, name }),
        ExportedItemKind::InlineMod => {
            if let ModuleScope::File { uri, mut mod_path } = module {
                mod_path.push(name);
                Some(SymbolKey::Module {
                    target: ModuleScope::File { uri, mod_path },
                })
            } else {
                None
            }
        }
        ExportedItemKind::ExternalMod => None,
    }
}

fn is_prelude_enum(name: &str) -> bool {
    matches!(name, "Option" | "Result")
}

struct BuildCtx<'a> {
    uri: &'a str,
    tokens: &'a [Token],
    typed: &'a TypedProgram,
    is_external: bool,
    resolved_imports: &'a HashMap<Vec<String>, String>,
    exports_by_uri: &'a HashMap<String, FileExports>,
    /// Current inline `mod` path within `self.uri` (empty at file root).
    mod_path: Vec<String>,
    /// Lexical stack of module/import bindings (index 0 = file root, pushed for inline `mod` blocks).
    scope_stack: Vec<ScopeBindings>,
}

impl<'a> BuildCtx<'a> {
    fn current_module_scope(&self) -> ModuleScope {
        ModuleScope::File {
            uri: self.uri.to_string(),
            mod_path: self.mod_path.clone(),
        }
    }

    fn lookup_exports(&self, scope: &ModuleScope) -> Option<&'a ModuleExports> {
        match scope {
            ModuleScope::File { uri, mod_path } => {
                self.exports_by_uri.get(uri)?.lookup_mod(mod_path)
            }
            ModuleScope::Builtin | ModuleScope::Unresolved => None,
        }
    }

    /// Resolves a module path (e.g. `["alpha"]`, `["alpha", "inner"]`, `["inner"]`) to a `ModuleScope`.
    fn resolve_module_path(&self, segs: &[String]) -> Option<ModuleScope> {
        if segs.is_empty() {
            return None;
        }
        // 1. Check lexical module bindings for the first segment, then walk inline mods.
        for scope in self.scope_stack.iter().rev() {
            if let Some(base) = scope.modules.get(&segs[0]) {
                if segs.len() == 1 {
                    return Some(base.clone());
                }
                if let ModuleScope::File { uri, mod_path } = base {
                    let mut candidate = mod_path.clone();
                    candidate.extend(segs[1..].iter().cloned());
                    if self
                        .exports_by_uri
                        .get(uri)
                        .and_then(|fe| fe.lookup_mod(&candidate))
                        .is_some()
                    {
                        return Some(ModuleScope::File {
                            uri: uri.clone(),
                            mod_path: candidate,
                        });
                    }
                }
            }
        }
        // 2. Check current file's inline mods along current mod_path and ancestors.
        if let Some(cur_exports) = self.exports_by_uri.get(self.uri) {
            for depth in (0..=self.mod_path.len()).rev() {
                let mut candidate = self.mod_path[..depth].to_vec();
                candidate.extend(segs.iter().cloned());
                if cur_exports.lookup_mod(&candidate).is_some() {
                    return Some(ModuleScope::File {
                        uri: self.uri.to_string(),
                        mod_path: candidate,
                    });
                }
            }
        }
        // 3. Check `resolved_imports` for exact or prefix file matches.
        for prefix_len in (1..=segs.len()).rev() {
            if let Some(target_uri) = self.resolved_imports.get(&segs[..prefix_len]) {
                let rest = &segs[prefix_len..];
                if rest.is_empty() {
                    // Confirm this resolved to the module itself (not a parent file via flexible resolution)
                    if let Some(mod_name) = module_name_from_uri(target_uri) {
                        if segs[prefix_len - 1] == mod_name {
                            return Some(ModuleScope::file_root(target_uri.clone()));
                        }
                    } else {
                        return Some(ModuleScope::file_root(target_uri.clone()));
                    }
                } else if self
                    .exports_by_uri
                    .get(target_uri)
                    .and_then(|fe| fe.lookup_mod(rest))
                    .is_some()
                {
                    return Some(ModuleScope::File {
                        uri: target_uri.clone(),
                        mod_path: rest.to_vec(),
                    });
                }
            }
        }
        None
    }

    /// Splits a full import path (e.g. `["alpha", "inner", "helper"]` or `["alpha"]`) into
    /// `(base_module_scope, remaining_segments)`.
    fn split_import_path(&self, full_path: &[String]) -> Option<(ModuleScope, Vec<String>)> {
        if full_path.is_empty() {
            return None;
        }
        // First check if the first segment is an inline module in the current file (e.g. `use inner::helper;`).
        if let Some(cur_exports) = self.exports_by_uri.get(self.uri) {
            for depth in (0..=self.mod_path.len()).rev() {
                let mut candidate = self.mod_path[..depth].to_vec();
                candidate.push(full_path[0].clone());
                if cur_exports.lookup_mod(&candidate).is_some() {
                    let mut mod_path = candidate;
                    let mut idx = 1;
                    while idx < full_path.len() {
                        let mut next = mod_path.clone();
                        next.push(full_path[idx].clone());
                        if cur_exports.lookup_mod(&next).is_some() {
                            mod_path = next;
                            idx += 1;
                        } else {
                            break;
                        }
                    }
                    return Some((
                        ModuleScope::File {
                            uri: self.uri.to_string(),
                            mod_path,
                        },
                        full_path[idx..].to_vec(),
                    ));
                }
            }
        }

        // Next check `resolved_imports` for `full_path` or its longest prefix.
        let mut target_uri_opt = self.resolved_imports.get(full_path).cloned();
        if target_uri_opt.is_none() {
            for prefix_len in (1..full_path.len()).rev() {
                if let Some(u) = self.resolved_imports.get(&full_path[..prefix_len]) {
                    target_uri_opt = Some(u.clone());
                    break;
                }
            }
        }
        let target_uri = target_uri_opt?;

        // Determine how many leading segments of `full_path` identify the target file itself.
        let mut split_idx = full_path.len();
        if let Some(file_mod_name) = module_name_from_uri(&target_uri) {
            // Find the rightmost segment matching the file's module name.
            if let Some(pos) = full_path.iter().rposition(|s| s == &file_mod_name) {
                split_idx = pos + 1;
            }
        }

        // Walk any inline `mod` segments inside `target_uri` starting at `split_idx`.
        let mut mod_path = Vec::new();
        let mut idx = split_idx;
        if let Some(fe) = self.exports_by_uri.get(&target_uri) {
            while idx < full_path.len() {
                let mut next = mod_path.clone();
                next.push(full_path[idx].clone());
                if fe.lookup_mod(&next).is_some() {
                    mod_path = next;
                    idx += 1;
                } else {
                    break;
                }
            }
        }

        Some((
            ModuleScope::File {
                uri: target_uri,
                mod_path,
            },
            full_path[idx..].to_vec(),
        ))
    }

    /// Collects bindings from `items` into the top `ScopeBindings` frame (single pass over
    /// `Item::Mod` and `Item::Import` so order of declarations within a module doesn't matter).
    fn populate_scope_bindings(&mut self, items: &[Item]) {
        // 1. Register all inline and external `mod` declarations first so `use inner::foo;` works.
        for item in items {
            if let Item::Mod(m) = item {
                if m.items.is_some() {
                    let mut child_path = self.mod_path.clone();
                    child_path.push(m.name.clone());
                    if let Some(top) = self.scope_stack.last_mut() {
                        top.modules.insert(
                            m.name.clone(),
                            ModuleScope::File {
                                uri: self.uri.to_string(),
                                mod_path: child_path,
                            },
                        );
                    }
                } else if let Some(target_uri) = self.resolved_imports.get(&vec![m.name.clone()]) {
                    let scope = ModuleScope::file_root(target_uri.clone());
                    if let Some(top) = self.scope_stack.last_mut() {
                        top.modules.insert(m.name.clone(), scope.clone());
                        if !top.glob_modules.contains(&scope) {
                            top.glob_modules.push(scope);
                        }
                    }
                }
            }
        }

        // 2. Register all `import` / `use` declarations.
        for item in items {
            if let Item::Import(imp) = item {
                self.register_import_decl(&[], imp);
            }
        }
    }

    fn register_import_decl(&mut self, prefix: &[String], decl: &ImportDecl) {
        let mut full_path = prefix.to_vec();
        full_path.extend(decl.path.iter().cloned());

        match &decl.kind {
            ImportKind::Group(children) => {
                for child in children {
                    self.register_import_decl(&full_path, child);
                }
            }
            ImportKind::Glob => {
                if let Some((mod_scope, rem)) = self.split_import_path(&full_path) {
                    if rem.is_empty() {
                        if let Some(top) = self.scope_stack.last_mut() {
                            if !top.glob_modules.contains(&mod_scope) {
                                top.glob_modules.push(mod_scope);
                            }
                        }
                    }
                }
            }
            ImportKind::Simple => {
                if let Some((mod_scope, rem)) = self.split_import_path(&full_path) {
                    if rem.is_empty() {
                        // Whole module import: `import alpha;` or `use alpha::sub;`
                        if let Some(local_name) = full_path.last() {
                            if let Some(top) = self.scope_stack.last_mut() {
                                top.modules.insert(local_name.clone(), mod_scope.clone());
                                if !top.glob_modules.contains(&mod_scope) {
                                    top.glob_modules.push(mod_scope);
                                }
                            }
                        }
                    } else if rem.len() == 1 {
                        // Specific item import: `use alpha::helper;`
                        let item_name = &rem[0];
                        if let Some(kind) = self
                            .lookup_exports(&mod_scope)
                            .and_then(|ex| ex.items.get(item_name).copied())
                        {
                            if let Some(top) = self.scope_stack.last_mut() {
                                top.explicit_items.insert(
                                    item_name.clone(),
                                    ImportedItemBinding {
                                        module: mod_scope,
                                        kind,
                                        original_name: item_name.clone(),
                                        is_alias: false,
                                    },
                                );
                            }
                        }
                    }
                }
            }
            ImportKind::Alias(alias) => {
                if let Some((mod_scope, rem)) = self.split_import_path(&full_path) {
                    if rem.is_empty() {
                        // Module alias: `import alpha as a;`
                        if let Some(top) = self.scope_stack.last_mut() {
                            top.modules.insert(alias.clone(), mod_scope);
                        }
                    } else if rem.len() == 1 {
                        // Item alias: `use alpha::helper as h;`
                        let item_name = &rem[0];
                        if let Some(kind) = self
                            .lookup_exports(&mod_scope)
                            .and_then(|ex| ex.items.get(item_name).copied())
                        {
                            if let Some(top) = self.scope_stack.last_mut() {
                                top.explicit_items.insert(
                                    alias.clone(),
                                    ImportedItemBinding {
                                        module: mod_scope,
                                        kind,
                                        original_name: item_name.clone(),
                                        is_alias: true,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    /// Resolves an unqualified item name in the current lexical scope.
    /// Returns `(module_scope, kind, original_name, is_alias)`.
    fn resolve_unqualified_item(
        &self,
        name: &str,
    ) -> Option<(ModuleScope, ExportedItemKind, String, bool)> {
        // 1. Current inline mod and its enclosing modules in the current file
        if let Some(cur_exports) = self.exports_by_uri.get(self.uri) {
            for depth in (0..=self.mod_path.len()).rev() {
                let mp = &self.mod_path[..depth];
                if let Some(mod_ex) = cur_exports.lookup_mod(mp) {
                    if let Some(&kind) = mod_ex.items.get(name) {
                        if !matches!(kind, ExportedItemKind::InlineMod | ExportedItemKind::ExternalMod) {
                            return Some((
                                ModuleScope::File {
                                    uri: self.uri.to_string(),
                                    mod_path: mp.to_vec(),
                                },
                                kind,
                                name.to_string(),
                                false,
                            ));
                        }
                    }
                }
            }
        }

        // 2. Explicit imports in lexical scope stack (innermost first)
        for scope in self.scope_stack.iter().rev() {
            if let Some(binding) = scope.explicit_items.get(name) {
                return Some((
                    binding.module.clone(),
                    binding.kind,
                    binding.original_name.clone(),
                    binding.is_alias,
                ));
            }
        }

        // 3. Glob / whole-module imports in lexical scope stack (innermost first)
        for scope in self.scope_stack.iter().rev() {
            for mod_scope in &scope.glob_modules {
                if let Some(mod_ex) = self.lookup_exports(mod_scope) {
                    if let Some(&kind) = mod_ex.items.get(name) {
                        if !matches!(kind, ExportedItemKind::InlineMod | ExportedItemKind::ExternalMod) {
                            return Some((
                                mod_scope.clone(),
                                kind,
                                name.to_string(),
                                false,
                            ));
                        }
                    }
                }
            }
        }

        // 4. Builtins / prelude
        if builtin_signature(name).is_some() {
            return Some((
                ModuleScope::Builtin,
                ExportedItemKind::Function,
                name.to_string(),
                false,
            ));
        }
        if is_prelude_enum(name) {
            return Some((
                ModuleScope::Builtin,
                ExportedItemKind::Enum,
                name.to_string(),
                false,
            ));
        }

        None
    }

    /// Resolves an unqualified type name to `(SymbolKey, Type, ModuleScope, is_alias)`.
    fn resolve_unqualified_type(&self, name: &str) -> (SymbolKey, Type, ModuleScope, bool) {
        if let Some((module, kind, orig_name, is_alias)) = self.resolve_unqualified_item(name) {
            let ty = match kind {
                ExportedItemKind::Enum => Type::Enum(orig_name.clone()),
                _ => Type::Struct(orig_name.clone()),
            };
            let key = match kind {
                ExportedItemKind::Enum => SymbolKey::Enum {
                    module: module.clone(),
                    name: orig_name,
                },
                ExportedItemKind::TypeAlias => SymbolKey::TypeAlias {
                    module: module.clone(),
                    name: orig_name,
                },
                ExportedItemKind::Trait => SymbolKey::Trait {
                    module: module.clone(),
                    name: orig_name,
                },
                ExportedItemKind::Effect => SymbolKey::Effect {
                    module: module.clone(),
                    name: orig_name,
                },
                _ => SymbolKey::Struct {
                    module: module.clone(),
                    name: orig_name,
                },
            };
            return (key, ty, module, is_alias);
        }
        if self.typed.enums.contains_key(name) {
            (
                SymbolKey::Enum {
                    module: ModuleScope::Unresolved,
                    name: name.to_string(),
                },
                Type::Enum(name.to_string()),
                ModuleScope::Unresolved,
                false,
            )
        } else {
            (
                SymbolKey::Struct {
                    module: ModuleScope::Unresolved,
                    name: name.to_string(),
                },
                Type::Struct(name.to_string()),
                ModuleScope::Unresolved,
                false,
            )
        }
    }

    /// Resolves a qualified path `segs` (length >= 2) where a prefix may be a module path.
    /// Returns `(module_scope, module_prefix_len, remaining_item_segments)`.
    fn resolve_qualified_prefix<'b>(
        &self,
        segs: &'b [String],
    ) -> Option<(ModuleScope, usize, &'b [String])> {
        if segs.len() < 2 {
            return None;
        }
        for prefix_len in (1..segs.len()).rev() {
            if let Some(mod_scope) = self.resolve_module_path(&segs[..prefix_len]) {
                return Some((mod_scope, prefix_len, &segs[prefix_len..]));
            }
        }
        None
    }

    /// Emits `SymbolKey::Module` occurrence(s) for a module prefix inside `span` and returns
    /// the byte offset after the last module segment token.
    fn emit_module_prefix_occurrences(
        &self,
        mod_segs: &[String],
        mod_scope: &ModuleScope,
        span: Span,
        index: &mut FileIndex,
    ) -> usize {
        let mut cursor = span.start;
        for (idx, seg) in mod_segs.iter().enumerate() {
            let search = Span::new(cursor, span.end.max(cursor));
            let seg_span = find_ident_span_in(self.tokens, seg, search);
            let seg_target = if idx + 1 == mod_segs.len() {
                mod_scope.clone()
            } else {
                self.resolve_module_path(&mod_segs[..=idx])
                    .unwrap_or_else(|| mod_scope.clone())
            };
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Module { target: seg_target },
                name: seg.clone(),
                uri: self.uri.to_string(),
                span: seg_span,
                is_definition: false,
                is_alias: false,
                inferred_type: None,
            });
            cursor = seg_span.end;
        }
        cursor
    }
}

/// Builds a scope-aware symbol index for a single file using its AST, tokens, merged `TypedProgram`,
/// resolved imports, and lightweight cached per-file export tables.
pub fn build_file_index(
    uri: &str,
    program: &Program,
    tokens: &[Token],
    typed: &TypedProgram,
    is_external: bool,
    resolved_imports: &HashMap<Vec<String>, String>,
    exports_by_uri: &HashMap<String, FileExports>,
) -> FileIndex {
    let mut index = FileIndex::default();
    let mut ctx = BuildCtx {
        uri,
        tokens,
        typed,
        is_external,
        resolved_imports,
        exports_by_uri,
        mod_path: Vec::new(),
        scope_stack: vec![ScopeBindings::default()],
    };
    ctx.populate_scope_bindings(&program.items);
    for item in &program.items {
        index_item(item, &mut ctx, &mut index);
    }
    index
}

fn index_import_occurrences(
    prefix: &[String],
    decl: &ImportDecl,
    ctx: &BuildCtx<'_>,
    index: &mut FileIndex,
) {
    let mut full_path = prefix.to_vec();
    full_path.extend(decl.path.iter().cloned());

    match &decl.kind {
        ImportKind::Group(children) => {
            if let Some((mod_scope, rem)) = ctx.split_import_path(&full_path) {
                if rem.is_empty() {
                    let mod_path = full_path.join("::");
                    index.occurrences.push(SymbolOccurrence {
                        key: SymbolKey::Module { target: mod_scope },
                        name: mod_path,
                        uri: ctx.uri.to_string(),
                        span: decl.span,
                        is_definition: false,
                        is_alias: false,
                        inferred_type: None,
                    });
                }
            }
            for child in children {
                index_import_occurrences(&full_path, child, ctx, index);
            }
        }
        ImportKind::Glob => {
            let target = ctx
                .split_import_path(&full_path)
                .map(|(s, _)| s)
                .unwrap_or(ModuleScope::Unresolved);
            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Module { target },
                name: full_path.join("::"),
                uri: ctx.uri.to_string(),
                span: decl.span,
                is_definition: false,
                is_alias: false,
                inferred_type: None,
            });
        }
        ImportKind::Simple | ImportKind::Alias(_) => {
            if let Some((mod_scope, rem)) = ctx.split_import_path(&full_path) {
                if rem.is_empty() {
                    index.occurrences.push(SymbolOccurrence {
                        key: SymbolKey::Module { target: mod_scope },
                        name: full_path.join("::"),
                        uri: ctx.uri.to_string(),
                        span: decl.span,
                        is_definition: false,
                        is_alias: false,
                        inferred_type: None,
                    });
                } else {
                    // Emit outer module occurrence for the statement span (for clicking on module prefix),
                    // and a tighter occurrence for the imported symbol name itself.
                    let mod_seg_count = full_path.len() - rem.len();
                    let mod_prefix_name = full_path[..mod_seg_count].join("::");
                    if !mod_prefix_name.is_empty() {
                        index.occurrences.push(SymbolOccurrence {
                            key: SymbolKey::Module {
                                target: mod_scope.clone(),
                            },
                            name: mod_prefix_name,
                            uri: ctx.uri.to_string(),
                            span: decl.span,
                            is_definition: false,
                            is_alias: false,
                            inferred_type: None,
                        });
                    }
                    if rem.len() == 1 {
                        let item_name = &rem[0];
                        if let Some(kind) = ctx
                            .lookup_exports(&mod_scope)
                            .and_then(|ex| ex.items.get(item_name).copied())
                        {
                            if let Some(key) =
                                symbol_key_for_exported(kind, mod_scope, item_name.clone())
                            {
                                let item_span = find_ident_span_in(ctx.tokens, item_name, decl.span);
                                index.occurrences.push(SymbolOccurrence {
                                    key,
                                    name: item_name.clone(),
                                    uri: ctx.uri.to_string(),
                                    span: item_span,
                                    is_definition: false,
                                    is_alias: false,
                                    inferred_type: None,
                                });
                            }
                        }
                    }
                }
            } else {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Module {
                        target: ModuleScope::Unresolved,
                    },
                    name: full_path.join("::"),
                    uri: ctx.uri.to_string(),
                    span: decl.span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: None,
                });
            }
        }
    }
}

fn index_item(item: &Item, ctx: &mut BuildCtx<'_>, index: &mut FileIndex) {
    let uri = ctx.uri;
    let tokens = ctx.tokens;
    let typed = ctx.typed;
    let is_external = ctx.is_external;
    let cur_mod = ctx.current_module_scope();

    match item {
        Item::Import(imp) => {
            index_import_occurrences(&[], imp, ctx, index);
        }
        Item::Mod(m) => {
            let name_span = find_ident_span_in(tokens, &m.name, m.span);
            let target_scope = if m.items.is_some() {
                let mut child_path = ctx.mod_path.clone();
                child_path.push(m.name.clone());
                ModuleScope::File {
                    uri: uri.to_string(),
                    mod_path: child_path,
                }
            } else if let Some(target_uri) = ctx.resolved_imports.get(&vec![m.name.clone()]) {
                ModuleScope::file_root(target_uri.clone())
            } else {
                ModuleScope::Unresolved
            };
            let key = SymbolKey::Module {
                target: target_scope,
            };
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
                is_alias: false,
                inferred_type: None,
            });
            if let Some(sub_items) = &m.items {
                ctx.mod_path.push(m.name.clone());
                ctx.scope_stack.push(ScopeBindings::default());
                ctx.populate_scope_bindings(sub_items);
                for sub in sub_items {
                    index_item(sub, ctx, index);
                }
                ctx.scope_stack.pop();
                ctx.mod_path.pop();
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
            let key = SymbolKey::Struct {
                module: cur_mod.clone(),
                name: s.name.clone(),
            };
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
                is_alias: false,
                inferred_type: Some(Type::Struct(s.name.clone())),
            });

            visit_generic_params(&s.generics, ctx, index);

            if let StructKind::Tuple(tys) = &s.kind {
                for t in tys {
                    visit_type_expr(t, ctx, index);
                }
            }

            for field in &s.fields {
                let f_name_span = find_ident_span_in(tokens, &field.name, field.span);
                let f_key = SymbolKey::Field {
                    module: cur_mod.clone(),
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
                    format_type_expr(&field.ty)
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
                    is_alias: false,
                    inferred_type: f_ty,
                });
                visit_type_expr(&field.ty, ctx, index);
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
            let key = SymbolKey::Enum {
                module: cur_mod.clone(),
                name: e.name.clone(),
            };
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
                is_alias: false,
                inferred_type: Some(Type::Enum(e.name.clone())),
            });

            visit_generic_params(&e.generics, ctx, index);

            for v in &e.variants {
                let v_name_span = find_ident_span_in(tokens, &v.name, v.span);
                let v_key = SymbolKey::EnumVariant {
                    module: cur_mod.clone(),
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
                    is_alias: false,
                    inferred_type: Some(Type::Enum(e.name.clone())),
                });

                match &v.kind {
                    VariantKind::Unit => {}
                    VariantKind::Tuple(tys) => {
                        for t in tys {
                            visit_type_expr(t, ctx, index);
                        }
                    }
                    VariantKind::Struct(fs) => {
                        for f in fs {
                            visit_type_expr(&f.ty, ctx, index);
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
            let key = SymbolKey::Trait {
                module: cur_mod.clone(),
                name: t.name.clone(),
            };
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
                is_alias: false,
                inferred_type: None,
            });

            visit_generic_params(&t.generics, ctx, index);

            for tm in &t.methods {
                let m_name_span = find_ident_span_in(tokens, &tm.sig.name, tm.span);
                let m_key = SymbolKey::TraitMethod {
                    module: cur_mod.clone(),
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
                    is_alias: false,
                    inferred_type: None,
                });
                for p in &tm.sig.params {
                    visit_type_expr(&p.ty, ctx, index);
                }
                if let Some(rt) = &tm.sig.return_type {
                    visit_type_expr(rt, ctx, index);
                }
                if let Some(body) = &tm.default_body {
                    let mut scopes = vec![HashMap::new()];
                    visit_block(body, &tm.sig.name, ctx, &mut scopes, index);
                }
            }
        }
        Item::Impl(imp) => {
            let impl_title = format_impl_title(imp);
            let target_name = extract_type_expr_name(&imp.target_type)
                .unwrap_or_else(|| format_type_expr(&imp.target_type));
            let trait_name = imp.trait_ref.as_ref().and_then(extract_type_expr_name);
            let target_scope = resolve_type_expr_scope(&imp.target_type, ctx)
                .filter(|s| !s.is_unresolved())
                .unwrap_or_else(|| cur_mod.clone());
            let impl_key = SymbolKey::Impl {
                module: cur_mod.clone(),
                title: impl_title.clone(),
            };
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

            visit_generic_params(&imp.generics, ctx, index);
            if let Some(tr) = &imp.trait_ref {
                visit_type_expr(tr, ctx, index);
            }
            visit_type_expr(&imp.target_type, ctx, index);

            let self_ty = if typed.enums.contains_key(&target_name) {
                Type::Enum(target_name.clone())
            } else {
                Type::Struct(target_name.clone())
            };

            for ta in &imp.assoc_types {
                let ta_span = find_ident_span_in(tokens, &ta.name, ta.span);
                let ta_key = SymbolKey::TypeAlias {
                    module: cur_mod.clone(),
                    name: ta.name.clone(),
                };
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
                visit_type_expr(&ta.ty, ctx, index);
            }

            for c in &imp.consts {
                index_const_def(c, Some(&impl_title), ctx, index);
            }

            for m in &imp.methods {
                let m_name_span = find_ident_span_in(tokens, &m.name, m.span);
                let m_key = SymbolKey::Method {
                    module: target_scope.clone(),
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
                    is_alias: false,
                    inferred_type: None,
                });

                visit_generic_params(&m.generics, ctx, index);
                let mut scopes: Vec<HashMap<String, LocalScopeEntry>> = vec![HashMap::new()];
                let mangled = format!("{}__{}", target_name, m.name);
                let sig = typed.functions.get(&mangled);

                for (p_idx, param) in m.params.iter().enumerate() {
                    let p_name_span = find_ident_span_in(tokens, &param.name, param.span);
                    let (p_ty, p_ty_scope) = if param.name == "self" {
                        (
                            Some(match &param.ty.kind {
                                TypeExprKind::Ref { mutable, .. } => Type::Ref {
                                    mutable: *mutable,
                                    inner: Box::new(self_ty.clone()),
                                },
                                _ => self_ty.clone(),
                            }),
                            Some(target_scope.clone()),
                        )
                    } else {
                        (
                            sig.and_then(|s| s.params.get(p_idx))
                                .map(|(_, _, t)| t.clone()),
                            resolve_type_expr_scope(&param.ty, ctx),
                        )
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
                        is_alias: false,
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
                    scopes[0].insert(param.name.clone(), (p_key, p_ty, p_ty_scope));
                    if param.name != "self" {
                        visit_type_expr(&param.ty, ctx, index);
                    }
                }

                if let Some(rt) = &m.return_type {
                    visit_type_expr(rt, ctx, index);
                }

                visit_block(&m.body, &m.name, ctx, &mut scopes, index);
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
                key: SymbolKey::Impl {
                    module: cur_mod,
                    title: label.clone(),
                },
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
            let (tkey, tty, _, is_alias) = ctx.resolve_unqualified_type(&ti.target_type);
            index.occurrences.push(SymbolOccurrence {
                key: tkey,
                name: ti.target_type.clone(),
                uri: uri.to_string(),
                span: target_span,
                is_definition: false,
                is_alias,
                inferred_type: Some(tty),
            });
        }
        Item::Function(f) => {
            let name_span = find_ident_span_in(tokens, &f.name, f.span);
            let detail = format_fn_signature(f, typed);
            let key = SymbolKey::Function {
                module: cur_mod,
                name: f.name.clone(),
            };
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
                is_alias: false,
                inferred_type: None,
            });

            visit_generic_params(&f.generics, ctx, index);

            let mut scopes: Vec<HashMap<String, LocalScopeEntry>> = vec![HashMap::new()];
            let sig = typed.functions.get(&f.name);

            for (p_idx, param) in f.params.iter().enumerate() {
                let p_name_span = find_ident_span_in(tokens, &param.name, param.span);
                let p_ty = sig
                    .and_then(|s| s.params.get(p_idx))
                    .map(|(_, _, t)| t.clone());
                let p_ty_scope = resolve_type_expr_scope(&param.ty, ctx);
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
                    is_alias: false,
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
                scopes[0].insert(param.name.clone(), (p_key, p_ty, p_ty_scope));
                visit_type_expr(&param.ty, ctx, index);
            }

            if let Some(rt) = &f.return_type {
                visit_type_expr(rt, ctx, index);
            }
            for fail_ty in &f.fails {
                visit_type_expr(fail_ty, ctx, index);
            }

            visit_block(&f.body, &f.name, ctx, &mut scopes, index);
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
            let key = SymbolKey::Function {
                module: cur_mod,
                name: ef.name.clone(),
            };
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
                is_alias: false,
                inferred_type: None,
            });
            for param in &ef.params {
                visit_type_expr(&param.ty, ctx, index);
            }
            if let Some(rt) = &ef.return_type {
                visit_type_expr(rt, ctx, index);
            }
        }
        Item::Static(st) => {
            let name_span = find_ident_span_in(tokens, &st.name, st.span);
            let ty = typed.statics.get(&st.name).map(|s| s.ty.clone());
            let detail = format!(
                "static {}{}: {}",
                if st.mutable { "mut " } else { "" },
                st.name,
                format_type_expr(&st.ty)
            );
            let key = SymbolKey::Static {
                module: cur_mod,
                name: st.name.clone(),
            };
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
                is_alias: false,
                inferred_type: ty,
            });
            visit_type_expr(&st.ty, ctx, index);
            let scopes = vec![HashMap::new()];
            visit_expr(&st.init, ctx, &scopes, index);
        }
        Item::Const(c) => {
            index_const_def(c, None, ctx, index);
        }
        Item::TypeAlias(ta) => {
            let name_span = find_ident_span_in(tokens, &ta.name, ta.span);
            let detail = format!("type {} = {}", ta.name, format_type_expr(&ta.ty));
            let key = SymbolKey::TypeAlias {
                module: cur_mod,
                name: ta.name.clone(),
            };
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
                is_alias: false,
                inferred_type: None,
            });
            visit_generic_params(&ta.generics, ctx, index);
            visit_type_expr(&ta.ty, ctx, index);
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
            let key = SymbolKey::Effect {
                module: cur_mod.clone(),
                name: ef.name.clone(),
            };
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
                is_alias: false,
                inferred_type: None,
            });
            visit_generic_params(&ef.generics, ctx, index);
            for op in &ef.operations {
                let op_span = find_ident_span_in(tokens, &op.name, op.span);
                let op_key = SymbolKey::EffectOp {
                    module: cur_mod.clone(),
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
                    is_alias: false,
                    inferred_type: None,
                });
                for p in &op.params {
                    visit_type_expr(&p.ty, ctx, index);
                }
                if let Some(rt) = &op.return_type {
                    visit_type_expr(rt, ctx, index);
                }
            }
        }
    }
}

fn index_const_def(
    c: &ConstDef,
    container: Option<&str>,
    ctx: &BuildCtx<'_>,
    index: &mut FileIndex,
) {
    let uri = ctx.uri;
    let name_span = find_ident_span_in(ctx.tokens, &c.name, c.span);
    let ty = ctx.typed.statics.get(&c.name).map(|s| s.ty.clone());
    let detail = format!("const {}: {}", c.name, format_type_expr(&c.ty));
    let key = SymbolKey::Const {
        module: ctx.current_module_scope(),
        name: c.name.clone(),
    };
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
        is_external: ctx.is_external,
    });
    index.occurrences.push(SymbolOccurrence {
        key,
        name: c.name.clone(),
        uri: uri.to_string(),
        span: name_span,
        is_definition: true,
        is_alias: false,
        inferred_type: ty,
    });
    visit_type_expr(&c.ty, ctx, index);
    let scopes = vec![HashMap::new()];
    visit_expr(&c.init, ctx, &scopes, index);
}

fn resolve_type_expr_scope(ty: &TypeExpr, ctx: &BuildCtx<'_>) -> Option<ModuleScope> {
    match &ty.kind {
        TypeExprKind::Named(name) | TypeExprKind::Generic { name, .. } => {
            if ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                return None;
            }
            let (_, _, scope, _) = ctx.resolve_unqualified_type(name);
            if scope.is_unresolved() {
                None
            } else {
                Some(scope)
            }
        }
        TypeExprKind::Path(segs) => {
            if let Some((mod_scope, _, _)) = ctx.resolve_qualified_prefix(segs) {
                Some(mod_scope)
            } else if let Some(last) = segs.last() {
                let (_, _, scope, _) = ctx.resolve_unqualified_type(last);
                if scope.is_unresolved() {
                    None
                } else {
                    Some(scope)
                }
            } else {
                None
            }
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner) => resolve_type_expr_scope(inner, ctx),
        _ => None,
    }
}

fn resolve_expr_type_scope(
    expr: &Expr,
    ctx: &BuildCtx<'_>,
    scopes: &[HashMap<String, LocalScopeEntry>],
) -> Option<ModuleScope> {
    match &expr.kind {
        ExprKind::StructLit { name, .. } => {
            let segs: Vec<String> = name.split("::").map(str::to_string).collect();
            if segs.len() >= 2 {
                ctx.resolve_qualified_prefix(&segs).map(|(s, _, _)| s)
            } else {
                let (_, _, scope, _) = ctx.resolve_unqualified_type(name);
                if scope.is_unresolved() {
                    None
                } else {
                    Some(scope)
                }
            }
        }
        ExprKind::PathCall { path, .. } => {
            if let Some((mod_scope, _, rem)) = ctx.resolve_qualified_prefix(path) {
                if rem.len() == 2 {
                    return Some(mod_scope);
                }
                return Some(mod_scope);
            }
            if path.len() >= 2 {
                let (_, _, scope, _) = ctx.resolve_unqualified_type(&path[path.len() - 2]);
                if !scope.is_unresolved() {
                    return Some(scope);
                }
            }
            None
        }
        ExprKind::Ident(name) => lookup_local(scopes, name).and_then(|(_, _, scope)| scope),
        ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Move(inner)
        | ExprKind::MutArg(inner)
        | ExprKind::Deref(inner) => resolve_expr_type_scope(inner, ctx, scopes),
        _ => None,
    }
}

fn visit_generic_params(
    generics: &[GenericParam],
    ctx: &BuildCtx<'_>,
    index: &mut FileIndex,
) {
    for gp in generics {
        if let GenericParam::Const { ty, .. } = gp {
            visit_type_expr(ty, ctx, index);
        }
    }
}

fn visit_type_expr(ty: &TypeExpr, ctx: &BuildCtx<'_>, index: &mut FileIndex) {
    let uri = ctx.uri;
    let tokens = ctx.tokens;
    match &ty.kind {
        TypeExprKind::Named(name) => {
            if !ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                let (key, resolved_ty, _, is_alias) = ctx.resolve_unqualified_type(name);
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: ty.span,
                    is_definition: false,
                    is_alias,
                    inferred_type: Some(resolved_ty),
                });
            }
        }
        TypeExprKind::Path(segs) => {
            if let Some(last) = segs.last() {
                if !ALL_PRIMITIVE_TYPES.contains(&last.as_str()) {
                    if let Some((mod_scope, prefix_len, rem)) = ctx.resolve_qualified_prefix(segs) {
                        let cursor = ctx.emit_module_prefix_occurrences(
                            &segs[..prefix_len],
                            &mod_scope,
                            ty.span,
                            index,
                        );
                        let item_name = rem.last().unwrap_or(last);
                        let last_span = find_ident_span_in(
                            tokens,
                            item_name,
                            Span::new(cursor, ty.span.end.max(cursor)),
                        );
                        let kind = ctx
                            .lookup_exports(&mod_scope)
                            .and_then(|ex| ex.items.get(item_name).copied());
                        let (key, resolved_ty) = match kind {
                            Some(ExportedItemKind::Enum) => (
                                SymbolKey::Enum {
                                    module: mod_scope,
                                    name: item_name.clone(),
                                },
                                Type::Enum(item_name.clone()),
                            ),
                            Some(ExportedItemKind::TypeAlias) => (
                                SymbolKey::TypeAlias {
                                    module: mod_scope,
                                    name: item_name.clone(),
                                },
                                Type::Struct(item_name.clone()),
                            ),
                            Some(ExportedItemKind::Trait) => (
                                SymbolKey::Trait {
                                    module: mod_scope,
                                    name: item_name.clone(),
                                },
                                Type::Struct(item_name.clone()),
                            ),
                            Some(ExportedItemKind::Effect) => (
                                SymbolKey::Effect {
                                    module: mod_scope,
                                    name: item_name.clone(),
                                },
                                Type::Struct(item_name.clone()),
                            ),
                            _ => (
                                SymbolKey::Struct {
                                    module: mod_scope,
                                    name: item_name.clone(),
                                },
                                Type::Struct(item_name.clone()),
                            ),
                        };
                        index.occurrences.push(SymbolOccurrence {
                            key,
                            name: item_name.clone(),
                            uri: uri.to_string(),
                            span: last_span,
                            is_definition: false,
                            is_alias: false,
                            inferred_type: Some(resolved_ty),
                        });
                    } else {
                        let last_span = find_last_ident_span_in(tokens, last, ty.span);
                        let (key, resolved_ty, _, is_alias) = ctx.resolve_unqualified_type(last);
                        index.occurrences.push(SymbolOccurrence {
                            key,
                            name: last.clone(),
                            uri: uri.to_string(),
                            span: last_span,
                            is_definition: false,
                            is_alias,
                            inferred_type: Some(resolved_ty),
                        });
                    }
                }
            }
        }
        TypeExprKind::Generic { name, args } => {
            if !ALL_PRIMITIVE_TYPES.contains(&name.as_str()) {
                let (key, resolved_ty, _, is_alias) = ctx.resolve_unqualified_type(name);
                // Restrict the base name span to the prefix before `<` so generic args don't overlap
                let name_end = (ty.span.start + name.len()).min(ty.span.end);
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: Span::new(ty.span.start, name_end),
                    is_definition: false,
                    is_alias,
                    inferred_type: Some(resolved_ty),
                });
            }
            for arg in args {
                if let TypeArg::Type(t) = arg {
                    visit_type_expr(t, ctx, index);
                }
            }
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner)
        | TypeExprKind::Slice(inner) => {
            visit_type_expr(inner, ctx, index);
        }
        TypeExprKind::Array { elem, .. } | TypeExprKind::Simd { elem, .. } => {
            visit_type_expr(elem, ctx, index);
        }
        TypeExprKind::Tuple(elems) => {
            for e in elems {
                visit_type_expr(e, ctx, index);
            }
        }
        TypeExprKind::FnPtr { params, ret, .. } => {
            for p in params {
                visit_type_expr(p, ctx, index);
            }
            if let Some(r) = ret {
                visit_type_expr(r, ctx, index);
            }
        }
        TypeExprKind::Unit | TypeExprKind::Error => {}
    }
}

fn visit_pattern(
    pat: &Pattern,
    fn_name: &str,
    scope_span: Span,
    ctx: &BuildCtx<'_>,
    scopes: &mut Vec<HashMap<String, LocalScopeEntry>>,
    index: &mut FileIndex,
) {
    let uri = ctx.uri;
    match &pat.kind {
        PatternKind::Binding { name, mutable } => {
            if name == "_" {
                return;
            }
            let name_span = find_ident_span_in(ctx.tokens, name, pat.span);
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
                is_external: ctx.is_external,
            });
            index.occurrences.push(SymbolOccurrence {
                key: key.clone(),
                name: name.clone(),
                uri: uri.to_string(),
                span: name_span,
                is_definition: true,
                is_alias: false,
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
                top.insert(name.clone(), (key, None, None));
            }
        }
        PatternKind::Or(pats) | PatternKind::Tuple(pats) | PatternKind::Slice(pats) => {
            for p in pats {
                visit_pattern(p, fn_name, scope_span, ctx, scopes, index);
            }
        }
        PatternKind::Path(segs) => {
            record_enum_path_occurrences(segs, pat.span, ctx, index);
        }
        PatternKind::TupleVariant { path, fields } => {
            record_enum_path_occurrences(path, pat.span, ctx, index);
            for f in fields {
                visit_pattern(f, fn_name, scope_span, ctx, scopes, index);
            }
        }
        PatternKind::StructVariant { path, fields, .. } => {
            record_enum_path_occurrences(path, pat.span, ctx, index);
            for (_, opt_p) in fields {
                if let Some(p) = opt_p {
                    visit_pattern(p, fn_name, scope_span, ctx, scopes, index);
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
    ctx: &BuildCtx<'_>,
    index: &mut FileIndex,
) -> bool {
    if segs.len() < 2 {
        return false;
    }
    let uri = ctx.uri;
    let tokens = ctx.tokens;

    // Case 1: Module-qualified enum variant, e.g. `alpha::Color::Red` or `alpha::inner::Color::Red`
    if let Some((mod_scope, prefix_len, rem)) = ctx.resolve_qualified_prefix(segs) {
        if rem.len() == 2 {
            let enum_name = &rem[0];
            let variant_name = &rem[1];
            let is_enum = ctx
                .lookup_exports(&mod_scope)
                .and_then(|ex| ex.items.get(enum_name))
                .is_some_and(|k| *k == ExportedItemKind::Enum);
            if is_enum {
                let cursor = ctx.emit_module_prefix_occurrences(
                    &segs[..prefix_len],
                    &mod_scope,
                    span,
                    index,
                );
                let enum_span =
                    find_ident_span_in(tokens, enum_name, Span::new(cursor, span.end.max(cursor)));
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Enum {
                        module: mod_scope.clone(),
                        name: enum_name.clone(),
                    },
                    name: enum_name.clone(),
                    uri: uri.to_string(),
                    span: enum_span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: Some(Type::Enum(enum_name.clone())),
                });
                let var_search = Span::new(enum_span.end, span.end.max(enum_span.end));
                let var_span = find_ident_span_in(tokens, variant_name, var_search);
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::EnumVariant {
                        module: mod_scope,
                        enum_name: enum_name.clone(),
                        variant_name: variant_name.clone(),
                    },
                    name: variant_name.clone(),
                    uri: uri.to_string(),
                    span: var_span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: Some(Type::Enum(enum_name.clone())),
                });
                return true;
            }
        }
        return false;
    }

    // Case 2: Unqualified enum variant, e.g. `Color::Red` or `Option::Some`
    let enum_name = &segs[segs.len() - 2];
    let variant_name = &segs[segs.len() - 1];
    let (enum_scope, orig_enum_name, is_alias) =
        if let Some((scope, ExportedItemKind::Enum, orig, alias)) =
            ctx.resolve_unqualified_item(enum_name)
        {
            (scope, orig, alias)
        } else if ctx.typed.enums.contains_key(enum_name) {
            (ModuleScope::Unresolved, enum_name.clone(), false)
        } else {
            return false;
        };

    let enum_span = find_ident_span_in(tokens, enum_name, span);
    index.occurrences.push(SymbolOccurrence {
        key: SymbolKey::Enum {
            module: enum_scope.clone(),
            name: orig_enum_name.clone(),
        },
        name: enum_name.clone(),
        uri: uri.to_string(),
        span: enum_span,
        is_definition: false,
        is_alias,
        inferred_type: Some(Type::Enum(orig_enum_name.clone())),
    });
    let var_search = Span::new(enum_span.end, span.end.max(enum_span.end));
    let var_span = find_ident_span_in(tokens, variant_name, var_search);
    index.occurrences.push(SymbolOccurrence {
        key: SymbolKey::EnumVariant {
            module: enum_scope,
            enum_name: orig_enum_name.clone(),
            variant_name: variant_name.clone(),
        },
        name: variant_name.clone(),
        uri: uri.to_string(),
        span: var_span,
        is_definition: false,
        is_alias: false,
        inferred_type: Some(Type::Enum(orig_enum_name)),
    });
    true
}

fn visit_block(
    block: &Block,
    fn_name: &str,
    ctx: &BuildCtx<'_>,
    scopes: &mut Vec<HashMap<String, LocalScopeEntry>>,
    index: &mut FileIndex,
) {
    let uri = ctx.uri;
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
                visit_expr(init, ctx, scopes, index);
                if let Some(t) = ty {
                    visit_type_expr(t, ctx, index);
                }
                let name_span = find_ident_span_in(
                    ctx.tokens,
                    name,
                    Span::new(stmt.span.start, init.span.start.max(stmt.span.start)),
                );
                let inferred = ctx.typed.expr_types.get(&init.key()).cloned();
                let ty_scope = ty
                    .as_ref()
                    .and_then(|t| resolve_type_expr_scope(t, ctx))
                    .or_else(|| resolve_expr_type_scope(init, ctx, scopes));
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
                    is_external: ctx.is_external,
                });
                index.occurrences.push(SymbolOccurrence {
                    key: key.clone(),
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: name_span,
                    is_definition: true,
                    is_alias: false,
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
                    top.insert(name.clone(), (key, inferred, ty_scope));
                }
            }
            StmtKind::LetPat { pat, ty, init } => {
                visit_expr(init, ctx, scopes, index);
                if let Some(t) = ty {
                    visit_type_expr(t, ctx, index);
                }
                visit_pattern(pat, fn_name, block.span, ctx, scopes, index);
            }
            StmtKind::Assign { target, value } => {
                visit_expr(target, ctx, scopes, index);
                visit_expr(value, ctx, scopes, index);
            }
            StmtKind::Expr(e) => {
                visit_expr(e, ctx, scopes, index);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                visit_expr(cond, ctx, scopes, index);
                visit_block(then_block, fn_name, ctx, scopes, index);
                if let Some(eb) = else_block {
                    visit_block(eb, fn_name, ctx, scopes, index);
                }
            }
            StmtKind::While { cond, body } => {
                visit_expr(cond, ctx, scopes, index);
                visit_block(body, fn_name, ctx, scopes, index);
            }
            StmtKind::For { pat, iter, body } => {
                visit_expr(iter, ctx, scopes, index);
                scopes.push(HashMap::new());
                visit_pattern(pat, fn_name, body.span, ctx, scopes, index);
                visit_block(body, fn_name, ctx, scopes, index);
                scopes.pop();
            }
            StmtKind::Loop { body } | StmtKind::Scope { body } => {
                visit_block(body, fn_name, ctx, scopes, index);
            }
            StmtKind::Return(opt) | StmtKind::BreakVal(opt) => {
                if let Some(e) = opt {
                    visit_expr(e, ctx, scopes, index);
                }
            }
            StmtKind::Break | StmtKind::Continue | StmtKind::Error => {}
        }
    }
    if let Some(tail) = &block.tail_expr {
        visit_expr(tail, ctx, scopes, index);
    }
    scopes.pop();
}

fn lookup_local(
    scopes: &[HashMap<String, LocalScopeEntry>],
    name: &str,
) -> Option<LocalScopeEntry> {
    for scope in scopes.iter().rev() {
        if let Some(entry) = scope.get(name) {
            return Some(entry.clone());
        }
    }
    None
}

fn visit_expr(
    expr: &Expr,
    ctx: &BuildCtx<'_>,
    scopes: &[HashMap<String, LocalScopeEntry>],
    index: &mut FileIndex,
) {
    let uri = ctx.uri;
    let tokens = ctx.tokens;
    let typed = ctx.typed;
    let expr_ty = typed.expr_types.get(&expr.key()).cloned();
    match &expr.kind {
        ExprKind::Ident(name) => {
            if let Some((key, var_ty, _)) = lookup_local(scopes, name) {
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: expr_ty.or(var_ty),
                });
            } else if let Some((module, kind, orig_name, is_alias)) =
                ctx.resolve_unqualified_item(name)
            {
                if let Some(key) = symbol_key_for_exported(kind, module, orig_name.clone()) {
                    let inferred = match kind {
                        ExportedItemKind::Struct => Some(Type::Struct(orig_name)),
                        ExportedItemKind::Enum => Some(Type::Enum(orig_name)),
                        ExportedItemKind::Const | ExportedItemKind::Static => {
                            expr_ty.or_else(|| typed.statics.get(&orig_name).map(|s| s.ty.clone()))
                        }
                        _ => expr_ty,
                    };
                    index.occurrences.push(SymbolOccurrence {
                        key,
                        name: name.clone(),
                        uri: uri.to_string(),
                        span: expr.span,
                        is_definition: false,
                        is_alias,
                        inferred_type: inferred,
                    });
                }
            } else if typed.functions.contains_key(name) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Function {
                        module: ModuleScope::Unresolved,
                        name: name.clone(),
                    },
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: expr_ty,
                });
            } else if typed.structs.contains_key(name) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Struct {
                        module: ModuleScope::Unresolved,
                        name: name.clone(),
                    },
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: Some(Type::Struct(name.clone())),
                });
            } else if typed.enums.contains_key(name) {
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Enum {
                        module: ModuleScope::Unresolved,
                        name: name.clone(),
                    },
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: Some(Type::Enum(name.clone())),
                });
            } else if typed.statics.contains_key(name) {
                let key = if index
                    .defs
                    .iter()
                    .any(|d| d.kind == SymbolKindTag::Const && d.name == *name)
                {
                    SymbolKey::Const {
                        module: ModuleScope::Unresolved,
                        name: name.clone(),
                    }
                } else {
                    SymbolKey::Static {
                        module: ModuleScope::Unresolved,
                        name: name.clone(),
                    }
                };
                index.occurrences.push(SymbolOccurrence {
                    key,
                    name: name.clone(),
                    uri: uri.to_string(),
                    span: expr.span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: expr_ty
                        .or_else(|| typed.statics.get(name).map(|s| s.ty.clone())),
                });
            }
        }
        ExprKind::PathExpr(segs) => {
            if record_enum_path_occurrences(segs, expr.span, ctx, index) {
                return;
            }
            if let Some((mod_scope, prefix_len, rem)) = ctx.resolve_qualified_prefix(segs) {
                let cursor = ctx.emit_module_prefix_occurrences(
                    &segs[..prefix_len],
                    &mod_scope,
                    expr.span,
                    index,
                );
                if let Some(last) = rem.last() {
                    let last_span = find_ident_span_in(
                        tokens,
                        last,
                        Span::new(cursor, expr.span.end.max(cursor)),
                    );
                    let kind = ctx
                        .lookup_exports(&mod_scope)
                        .and_then(|ex| ex.items.get(last).copied());
                    let key_opt = match kind {
                        Some(k) => symbol_key_for_exported(k, mod_scope, last.clone()),
                        None if typed.functions.contains_key(last) => Some(SymbolKey::Function {
                            module: mod_scope,
                            name: last.clone(),
                        }),
                        None if typed.statics.contains_key(last) => Some(SymbolKey::Const {
                            module: mod_scope,
                            name: last.clone(),
                        }),
                        None => None,
                    };
                    if let Some(key) = key_opt {
                        index.occurrences.push(SymbolOccurrence {
                            key,
                            name: last.clone(),
                            uri: uri.to_string(),
                            span: last_span,
                            is_definition: false,
                            is_alias: false,
                            inferred_type: expr_ty,
                        });
                    }
                }
            } else if let Some(last) = segs.last() {
                let last_span = find_last_ident_span_in(tokens, last, expr.span);
                if typed.functions.contains_key(last) {
                    index.occurrences.push(SymbolOccurrence {
                        key: SymbolKey::Function {
                            module: ModuleScope::Unresolved,
                            name: last.clone(),
                        },
                        name: last.clone(),
                        uri: uri.to_string(),
                        span: last_span,
                        is_definition: false,
                        is_alias: false,
                        inferred_type: expr_ty,
                    });
                } else if typed.statics.contains_key(last) {
                    index.occurrences.push(SymbolOccurrence {
                        key: SymbolKey::Const {
                            module: ModuleScope::Unresolved,
                            name: last.clone(),
                        },
                        name: last.clone(),
                        uri: uri.to_string(),
                        span: last_span,
                        is_definition: false,
                        is_alias: false,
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
            visit_expr(inner, ctx, scopes, index);
        }
        ExprKind::Binary { lhs, rhs, .. } => {
            visit_expr(lhs, ctx, scopes, index);
            visit_expr(rhs, ctx, scopes, index);
        }
        ExprKind::Range { start, end, .. } => {
            visit_expr(start, ctx, scopes, index);
            visit_expr(end, ctx, scopes, index);
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            let callee_span = find_ident_span_in(tokens, callee, expr.span);
            let (key, is_alias) = if let Some((module, kind, orig_name, alias)) =
                ctx.resolve_unqualified_item(callee)
            {
                let k = symbol_key_for_exported(kind, module.clone(), orig_name.clone())
                    .unwrap_or(SymbolKey::Function {
                        module,
                        name: orig_name,
                    });
                (k, alias)
            } else if builtin_signature(callee).is_some() {
                (
                    SymbolKey::Function {
                        module: ModuleScope::Builtin,
                        name: callee.clone(),
                    },
                    false,
                )
            } else {
                (
                    SymbolKey::Function {
                        module: ModuleScope::Unresolved,
                        name: callee.clone(),
                    },
                    false,
                )
            };
            index.occurrences.push(SymbolOccurrence {
                key,
                name: callee.clone(),
                uri: uri.to_string(),
                span: callee_span,
                is_definition: false,
                is_alias,
                inferred_type: expr_ty,
            });
            for ta in type_args {
                visit_type_expr(ta, ctx, index);
            }
            for a in args {
                visit_expr(a, ctx, scopes, index);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            visit_expr(callee, ctx, scopes, index);
            for a in args {
                visit_expr(a, ctx, scopes, index);
            }
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            visit_expr(receiver, ctx, scopes, index);
            let method_search = Span::new(receiver.span.end, expr.span.end.max(receiver.span.end));
            let method_span = find_ident_span_in(tokens, method, method_search);
            let recv_scope = resolve_expr_type_scope(receiver, ctx, scopes);
            let recv_type_name = typed
                .expr_types
                .get(&receiver.key())
                .and_then(unwrap_struct_name)
                .map(str::to_string)
                .or_else(|| {
                    if let ExprKind::Ident(ref rname) = receiver.kind {
                        lookup_local(scopes, rname)
                            .and_then(|(_, ty, _)| ty)
                            .and_then(|t| unwrap_struct_name(&t).map(str::to_string))
                    } else {
                        None
                    }
                });
            if let Some(tname) = recv_type_name {
                let type_module = recv_scope.unwrap_or_else(|| {
                    let (_, _, scope, _) = ctx.resolve_unqualified_type(&tname);
                    scope
                });
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Method {
                        module: type_module,
                        type_name: tname,
                        method_name: method.clone(),
                    },
                    name: method.clone(),
                    uri: uri.to_string(),
                    span: method_span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: expr_ty,
                });
            }
            for a in args {
                visit_expr(a, ctx, scopes, index);
            }
        }
        ExprKind::PathCall {
            path,
            type_args,
            args,
        } => {
            for ta in type_args {
                if let TypeArg::Type(t) = ta {
                    visit_type_expr(t, ctx, index);
                }
            }
            if path.len() >= 2 {
                if record_enum_path_occurrences(path, expr.span, ctx, index) {
                    // Handled as enum tuple variant constructor (`Color::Red(...)` or `alpha::Color::Red(...)`)
                } else if let Some((mod_scope, prefix_len, rem)) =
                    ctx.resolve_qualified_prefix(path)
                {
                    let cursor = ctx.emit_module_prefix_occurrences(
                        &path[..prefix_len],
                        &mod_scope,
                        expr.span,
                        index,
                    );
                    if rem.len() == 1 {
                        // Module-qualified function call: `alpha::helper(...)` or `alpha::inner::helper(...)`
                        let tail = &rem[0];
                        let tail_span = find_ident_span_in(
                            tokens,
                            tail,
                            Span::new(cursor, expr.span.end.max(cursor)),
                        );
                        index.occurrences.push(SymbolOccurrence {
                            key: SymbolKey::Function {
                                module: mod_scope,
                                name: tail.clone(),
                            },
                            name: tail.clone(),
                            uri: uri.to_string(),
                            span: tail_span,
                            is_definition: false,
                            is_alias: false,
                            inferred_type: expr_ty,
                        });
                    } else if rem.len() == 2 {
                        // Module-qualified associated function/method call: `alpha::Config::new(...)`
                        let type_name = &rem[0];
                        let method_name = &rem[1];
                        let type_span = find_ident_span_in(
                            tokens,
                            type_name,
                            Span::new(cursor, expr.span.end.max(cursor)),
                        );
                        index.occurrences.push(SymbolOccurrence {
                            key: SymbolKey::Struct {
                                module: mod_scope.clone(),
                                name: type_name.clone(),
                            },
                            name: type_name.clone(),
                            uri: uri.to_string(),
                            span: type_span,
                            is_definition: false,
                            is_alias: false,
                            inferred_type: Some(Type::Struct(type_name.clone())),
                        });
                        let method_span = find_ident_span_in(
                            tokens,
                            method_name,
                            Span::new(type_span.end, expr.span.end.max(type_span.end)),
                        );
                        index.occurrences.push(SymbolOccurrence {
                            key: SymbolKey::Method {
                                module: mod_scope,
                                type_name: type_name.clone(),
                                method_name: method_name.clone(),
                            },
                            name: method_name.clone(),
                            uri: uri.to_string(),
                            span: method_span,
                            is_definition: false,
                            is_alias: false,
                            inferred_type: expr_ty,
                        });
                    }
                } else {
                    // Unqualified associated call (`Config::new(...)`, `Vec::new(...)`) or unresolved module call
                    let head = &path[path.len() - 2];
                    let tail = &path[path.len() - 1];
                    let head_span = find_ident_span_in(tokens, head, expr.span);
                    let resolved_head = ctx.resolve_unqualified_item(head);
                    let is_known_struct = matches!(
                        resolved_head.as_ref().map(|(_, k, _, _)| *k),
                        Some(ExportedItemKind::Struct)
                    ) || (resolved_head.is_none()
                        && typed.structs.contains_key(head));
                    let is_builtin_type_head = ALL_PRIMITIVE_TYPES.contains(&head.as_str())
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
                    let is_type_head = is_known_struct || is_builtin_type_head;
                    let head_module = if let Some((scope, _, _, _)) = &resolved_head {
                        scope.clone()
                    } else if is_builtin_type_head {
                        ModuleScope::Builtin
                    } else {
                        ModuleScope::Unresolved
                    };
                    if is_known_struct {
                        let (orig_name, is_alias) = resolved_head
                            .as_ref()
                            .map(|(_, _, n, a)| (n.clone(), *a))
                            .unwrap_or_else(|| (head.clone(), false));
                        index.occurrences.push(SymbolOccurrence {
                            key: SymbolKey::Struct {
                                module: head_module.clone(),
                                name: orig_name.clone(),
                            },
                            name: head.clone(),
                            uri: uri.to_string(),
                            span: head_span,
                            is_definition: false,
                            is_alias,
                            inferred_type: Some(Type::Struct(orig_name)),
                        });
                    }
                    let tail_search = Span::new(head_span.end, expr.span.end.max(head_span.end));
                    let tail_span = find_ident_span_in(tokens, tail, tail_search);
                    let tail_key = if is_type_head {
                        let orig_type = resolved_head
                            .as_ref()
                            .map(|(_, _, n, _)| n.clone())
                            .unwrap_or_else(|| head.clone());
                        SymbolKey::Method {
                            module: head_module,
                            type_name: orig_type,
                            method_name: tail.clone(),
                        }
                    } else {
                        SymbolKey::Function {
                            module: ModuleScope::Unresolved,
                            name: tail.clone(),
                        }
                    };
                    index.occurrences.push(SymbolOccurrence {
                        key: tail_key,
                        name: tail.clone(),
                        uri: uri.to_string(),
                        span: tail_span,
                        is_definition: false,
                        is_alias: false,
                        inferred_type: expr_ty,
                    });
                }
            }
            for a in args {
                visit_expr(a, ctx, scopes, index);
            }
        }
        ExprKind::StructLit {
            name,
            type_args,
            fields,
        } => {
            let segs: Vec<String> = name.split("::").map(str::to_string).collect();
            let (struct_module, orig_struct_name, display_struct_name, name_span, is_alias) =
                if segs.len() >= 2 {
                    let last = segs.last().cloned().unwrap_or_else(|| name.clone());
                    if let Some((mod_scope, prefix_len, rem)) = ctx.resolve_qualified_prefix(&segs)
                    {
                        let cursor = ctx.emit_module_prefix_occurrences(
                            &segs[..prefix_len],
                            &mod_scope,
                            expr.span,
                            index,
                        );
                        let sname = rem.last().cloned().unwrap_or(last);
                        let sspan = find_ident_span_in(
                            tokens,
                            &sname,
                            Span::new(cursor, expr.span.end.max(cursor)),
                        );
                        (mod_scope, sname.clone(), sname, sspan, false)
                    } else {
                        let sspan = find_ident_span_in(tokens, &last, expr.span);
                        (ModuleScope::Unresolved, last.clone(), last, sspan, false)
                    }
                } else {
                    let sspan = find_ident_span_in(tokens, name, expr.span);
                    if let Some((scope, _, orig, alias)) = ctx.resolve_unqualified_item(name) {
                        (scope, orig, name.clone(), sspan, alias)
                    } else {
                        (ModuleScope::Unresolved, name.clone(), name.clone(), sspan, false)
                    }
                };

            index.occurrences.push(SymbolOccurrence {
                key: SymbolKey::Struct {
                    module: struct_module.clone(),
                    name: orig_struct_name.clone(),
                },
                name: display_struct_name,
                uri: uri.to_string(),
                span: name_span,
                is_definition: false,
                is_alias,
                inferred_type: Some(Type::Struct(orig_struct_name.clone())),
            });
            for ta in type_args {
                visit_type_expr(ta, ctx, index);
            }
            let mut cursor = name_span.end;
            for (fname, fval) in fields {
                let search_span = Span::new(cursor, fval.span.start.max(cursor));
                let fspan = find_ident_span_in(tokens, fname, search_span);
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Field {
                        module: struct_module.clone(),
                        struct_name: orig_struct_name.clone(),
                        field_name: fname.clone(),
                    },
                    name: fname.clone(),
                    uri: uri.to_string(),
                    span: fspan,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: typed.expr_types.get(&fval.key()).cloned(),
                });
                visit_expr(fval, ctx, scopes, index);
                cursor = fval.span.end;
            }
        }
        ExprKind::EnumVariant {
            enum_name,
            variant,
            fields,
        } => {
            if let Some(en) = enum_name {
                let segs: Vec<String> = en.split("::").map(str::to_string).collect();
                let (enum_module, orig_enum_name, display_enum_name, enum_span, is_alias) =
                    if segs.len() >= 2 {
                        let last = segs.last().cloned().unwrap_or_else(|| en.clone());
                        if let Some((mod_scope, prefix_len, rem)) =
                            ctx.resolve_qualified_prefix(&segs)
                        {
                            let cursor = ctx.emit_module_prefix_occurrences(
                                &segs[..prefix_len],
                                &mod_scope,
                                expr.span,
                                index,
                            );
                            let ename = rem.last().cloned().unwrap_or(last);
                            let espan = find_ident_span_in(
                                tokens,
                                &ename,
                                Span::new(cursor, expr.span.end.max(cursor)),
                            );
                            (mod_scope, ename.clone(), ename, espan, false)
                        } else {
                            let espan = find_ident_span_in(tokens, &last, expr.span);
                            (ModuleScope::Unresolved, last.clone(), last, espan, false)
                        }
                    } else {
                        let espan = find_ident_span_in(tokens, en, expr.span);
                        if let Some((scope, _, orig, alias)) = ctx.resolve_unqualified_item(en) {
                            (scope, orig, en.clone(), espan, alias)
                        } else {
                            (ModuleScope::Unresolved, en.clone(), en.clone(), espan, false)
                        }
                    };
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Enum {
                        module: enum_module.clone(),
                        name: orig_enum_name.clone(),
                    },
                    name: display_enum_name,
                    uri: uri.to_string(),
                    span: enum_span,
                    is_definition: false,
                    is_alias,
                    inferred_type: Some(Type::Enum(orig_enum_name.clone())),
                });
                let var_search = Span::new(enum_span.end, expr.span.end.max(enum_span.end));
                let var_span = find_ident_span_in(tokens, variant, var_search);
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::EnumVariant {
                        module: enum_module,
                        enum_name: orig_enum_name.clone(),
                        variant_name: variant.clone(),
                    },
                    name: variant.clone(),
                    uri: uri.to_string(),
                    span: var_span,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: expr_ty.or(Some(Type::Enum(orig_enum_name))),
                });
            }
            match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    for e in es {
                        visit_expr(e, ctx, scopes, index);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    for (_, e) in fs {
                        visit_expr(e, ctx, scopes, index);
                    }
                }
            }
        }
        ExprKind::FieldAccess { base, field } => {
            visit_expr(base, ctx, scopes, index);
            let field_search = Span::new(base.span.end, expr.span.end);
            let fspan = find_last_ident_span_in(tokens, field, field_search);
            let base_scope = resolve_expr_type_scope(base, ctx, scopes);
            let struct_name = typed
                .expr_types
                .get(&base.key())
                .and_then(unwrap_struct_name)
                .map(str::to_string)
                .or_else(|| {
                    if let ExprKind::Ident(ref rname) = base.kind {
                        lookup_local(scopes, rname)
                            .and_then(|(_, ty, _)| ty)
                            .and_then(|t| unwrap_struct_name(&t).map(str::to_string))
                    } else {
                        None
                    }
                });
            if let Some(sname) = struct_name {
                let struct_module = base_scope.unwrap_or_else(|| {
                    let (_, _, scope, _) = ctx.resolve_unqualified_type(&sname);
                    scope
                });
                index.occurrences.push(SymbolOccurrence {
                    key: SymbolKey::Field {
                        module: struct_module,
                        struct_name: sname,
                        field_name: field.clone(),
                    },
                    name: field.clone(),
                    uri: uri.to_string(),
                    span: fspan,
                    is_definition: false,
                    is_alias: false,
                    inferred_type: expr_ty,
                });
            }
        }
        ExprKind::Tuple(elems) | ExprKind::ArrayLit(elems) => {
            for e in elems {
                visit_expr(e, ctx, scopes, index);
            }
        }
        ExprKind::TupleIndex { base, .. } => {
            visit_expr(base, ctx, scopes, index);
        }
        ExprKind::ArrayRepeat { value, .. } => {
            visit_expr(value, ctx, scopes, index);
        }
        ExprKind::Index { base, index: idx } => {
            visit_expr(base, ctx, scopes, index);
            visit_expr(idx, ctx, scopes, index);
        }
        ExprKind::Cast { expr: inner, ty } => {
            visit_expr(inner, ctx, scopes, index);
            visit_type_expr(ty, ctx, index);
        }
        ExprKind::SimdAssociatedCall { ty, args, .. } => {
            visit_type_expr(ty, ctx, index);
            for arg in args {
                visit_expr(arg, ctx, scopes, index);
            }
        }
        ExprKind::StringInterp { exprs, .. } => {
            for e in exprs {
                visit_expr(e, ctx, scopes, index);
            }
        }
        ExprKind::Closure { params, body } => {
            let mut inner_scopes = scopes.to_vec();
            let mut closure_scope = HashMap::new();
            for (pname, pty) in params {
                let p_ty_scope = pty.as_ref().and_then(|t| resolve_type_expr_scope(t, ctx));
                if let Some(t) = pty {
                    visit_type_expr(t, ctx, index);
                }
                let p_span = find_ident_span_in(tokens, pname, expr.span);
                let p_key = SymbolKey::Param {
                    uri: uri.to_string(),
                    fn_name: "<closure>".to_string(),
                    def_offset: p_span.start,
                };
                closure_scope.insert(pname.clone(), (p_key, None, p_ty_scope));
            }
            inner_scopes.push(closure_scope);
            visit_expr(body, ctx, &inner_scopes, index);
        }
        ExprKind::Match { scrutinee, arms } => {
            visit_expr(scrutinee, ctx, scopes, index);
            for arm in arms {
                let mut inner_scopes = scopes.to_vec();
                inner_scopes.push(HashMap::new());
                visit_pattern(&arm.pat, "", arm.span, ctx, &mut inner_scopes, index);
                if let Some(g) = &arm.guard {
                    visit_expr(g, ctx, &inner_scopes, index);
                }
                visit_expr(&arm.body, ctx, &inner_scopes, index);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            visit_expr(cond, ctx, scopes, index);
            let mut inner_scopes = scopes.to_vec();
            visit_block(then_block, "", ctx, &mut inner_scopes, index);
            if let Some(eb) = else_branch {
                visit_expr(eb, ctx, scopes, index);
            }
        }
        ExprKind::LoopExpr(block) | ExprKind::BlockExpr(block) | ExprKind::UnsafeBlock(block) => {
            let mut inner_scopes = scopes.to_vec();
            visit_block(block, "", ctx, &mut inner_scopes, index);
        }
        ExprKind::TryCatch {
            try_block,
            catch_pat,
            catch_block,
        } => {
            let mut inner_scopes = scopes.to_vec();
            visit_block(try_block, "", ctx, &mut inner_scopes, index);
            let mut catch_scopes = scopes.to_vec();
            catch_scopes.push(HashMap::new());
            visit_pattern(catch_pat, "", catch_block.span, ctx, &mut catch_scopes, index);
            visit_block(catch_block, "", ctx, &mut catch_scopes, index);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, e) in bindings {
                visit_expr(e, ctx, scopes, index);
            }
            let mut inner_scopes = scopes.to_vec();
            visit_block(body, "", ctx, &mut inner_scopes, index);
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
