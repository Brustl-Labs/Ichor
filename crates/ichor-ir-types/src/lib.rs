use std::collections::{HashMap, HashSet};
use std::fmt;

use ichor_span::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReprKind {
    /// Default ABI-free layout: compiler reorders fields by descending alignment.
    #[default]
    Ichor,
    /// `@repr(C)`: preserves field declaration order and C ABI alignment rules.
    C,
    /// `@repr(packed)`: preserves field declaration order with alignment = 1 (unaligned storage).
    Packed,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StructAttrs {
    pub repr: ReprKind,
    pub align: Option<usize>,
    pub layout_soa: bool,
    pub derives: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    I64,
    U64,
    F32,
    F64,
    Bool,
    Char,
    Str,
    Unit,
    Never,
    Struct(String),
    Enum(String),
    Generic { name: String, args: Vec<Type> },
    Tuple(Vec<Type>),
    Slice(Box<Type>),
    FnPtr {
        params: Vec<Type>,
        ret: Box<Type>,
        effects: Vec<String>,
        is_unsafe: bool,
        is_extern: bool,
    },
    Closure {
        params: Vec<Type>,
        ret: Box<Type>,
        effects: Vec<String>,
        captures: Box<Vec<(String, Type)>>,
    },
    TypeParam(String),
    Ref { mutable: bool, inner: Box<Type> },
    RawPtr { mutable: bool, inner: Box<Type> },
    Box(Box<Type>),
    Array { elem: Box<Type>, len: usize },
    Simd { elem: Box<Type>, lanes: usize },
    /// Poisoned type produced from error nodes or unresolved names to suppress cascading errors.
    Error,
}

impl Type {
    pub fn is_copy(&self) -> bool {
        match self {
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
            | Type::RawPtr { .. }
            | Type::Error => true,
            Type::Ref { mutable: false, .. } => true,
            Type::Array { elem, .. } => elem.is_copy(),
            Type::Tuple(elems) => elems.iter().all(|e| e.is_copy()),
            Type::Closure { captures, .. } => captures.is_empty(),
            Type::Box(_)
            | Type::Struct(_)
            | Type::Enum(_)
            | Type::Generic { .. }
            | Type::Slice(_)
            | Type::TypeParam(_)
            | Type::Ref { mutable: true, .. } => false,
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(
            self,
            Type::I8
                | Type::U8
                | Type::I16
                | Type::U16
                | Type::I32
                | Type::U32
                | Type::I64
                | Type::U64
        )
    }

    pub fn is_unsigned(&self) -> bool {
        matches!(self, Type::U8 | Type::U16 | Type::U32 | Type::U64)
    }

    pub fn is_signed_int(&self) -> bool {
        matches!(self, Type::I8 | Type::I16 | Type::I32 | Type::I64)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Type::F32 | Type::F64)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Type::Error)
    }

    pub fn is_simd_lane(&self) -> bool {
        self.is_numeric() || *self == Type::Bool
    }

    pub fn simd_parts(&self) -> Option<(&Type, usize)> {
        match self {
            Type::Simd { elem, lanes } => Some((elem.as_ref(), *lanes)),
            _ => None,
        }
    }

    pub fn is_lock_guard_struct(name: &str) -> bool {
        matches!(name, "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard")
    }

    pub fn needs_drop(&self, structs: &HashMap<String, StructInfo>) -> bool {
        let mut visited = HashSet::new();
        self.needs_drop_inner(structs, &mut visited)
    }

    fn needs_drop_inner(
        &self,
        structs: &HashMap<String, StructInfo>,
        visited: &mut HashSet<String>,
    ) -> bool {
        match self {
            Type::Box(_) => true,
            Type::Struct(name) => {
                // Async frames manage their own local drops inside `__poll_<fn>`.
                if name.starts_with("__AsyncFrame_") {
                    return false;
                }
                if Self::is_lock_guard_struct(name) {
                    return true;
                }
                if !visited.insert(name.clone()) {
                    return false;
                }
                structs
                    .get(name)
                    .map(|s| {
                        s.fields
                            .iter()
                            .any(|(_, ty)| ty.needs_drop_inner(structs, visited))
                    })
                    .unwrap_or(false)
            }
            Type::Array { elem, .. } => elem.needs_drop_inner(structs, visited),
            _ => false,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::I8 => write!(f, "i8"),
            Type::U8 => write!(f, "u8"),
            Type::I16 => write!(f, "i16"),
            Type::U16 => write!(f, "u16"),
            Type::I32 => write!(f, "i32"),
            Type::U32 => write!(f, "u32"),
            Type::I64 => write!(f, "i64"),
            Type::U64 => write!(f, "u64"),
            Type::F32 => write!(f, "f32"),
            Type::F64 => write!(f, "f64"),
            Type::Bool => write!(f, "bool"),
            Type::Char => write!(f, "char"),
            Type::Str => write!(f, "str"),
            Type::Unit => write!(f, "()"),
            Type::Never => write!(f, "!"),
            Type::Struct(s) | Type::Enum(s) | Type::TypeParam(s) => write!(f, "{}", s),
            Type::Generic { name, args } => {
                let s: Vec<String> = args.iter().map(|a| a.to_string()).collect();
                write!(f, "{}<{}>", name, s.join(", "))
            }
            Type::Tuple(elems) => {
                let s: Vec<String> = elems.iter().map(|e| e.to_string()).collect();
                write!(f, "({})", s.join(", "))
            }
            Type::Slice(inner) => write!(f, "[{}]", inner),
            Type::FnPtr {
                params,
                ret,
                effects,
                is_unsafe,
                is_extern,
            } => {
                let s: Vec<String> = params.iter().map(|p| p.to_string()).collect();
                let prefix = match (*is_unsafe, *is_extern) {
                    // SAFETY-REVIEW: Display formatting for extern/unsafe function pointer types.
                    (_, true) => "extern \"C\" fn",
                    // SAFETY-REVIEW: Display formatting for unsafe function pointer types.
                    (true, false) => "unsafe fn",
                    (false, false) => "fn",
                };
                if effects.is_empty() {
                    write!(f, "{}({}) -> {}", prefix, s.join(", "), ret)
                } else {
                    write!(
                        f,
                        "{}({}) -> {} needs {}",
                        prefix,
                        s.join(", "),
                        ret,
                        effects.join(", ")
                    )
                }
            }
            Type::Closure {
                params,
                ret,
                effects,
                captures,
            } => {
                let s: Vec<String> = params.iter().map(|p| p.to_string()).collect();
                if captures.is_empty() {
                    if effects.is_empty() {
                        write!(f, "fn({}) -> {}", s.join(", "), ret)
                    } else {
                        write!(
                            f,
                            "fn({}) -> {} needs {}",
                            s.join(", "),
                            ret,
                            effects.join(", ")
                        )
                    }
                } else if effects.is_empty() {
                    write!(f, "closure({}) -> {}", s.join(", "), ret)
                } else {
                    write!(
                        f,
                        "closure({}) -> {} needs {}",
                        s.join(", "),
                        ret,
                        effects.join(", ")
                    )
                }
            }
            Type::Ref {
                mutable: false,
                inner,
            } => write!(f, "&{}", inner),
            Type::Ref {
                mutable: true,
                inner,
            } => write!(f, "&mut {}", inner),
            Type::RawPtr {
                mutable: false,
                inner,
            } => write!(f, "*const {}", inner),
            Type::RawPtr {
                mutable: true,
                inner,
            } => write!(f, "*mut {}", inner),
            Type::Box(inner) => write!(f, "Box<{}>", inner),
            Type::Array { elem, len } => write!(f, "[{}; {}]", elem, len),
            Type::Simd { elem, lanes } => write!(f, "Simd<{}, {}>", elem, lanes),
            Type::Error => write!(f, "<error>"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StructInfo {
    pub name: String,
    pub attrs: StructAttrs,
    pub fields: Vec<(String, Type)>,
    pub field_spans: HashMap<String, Span>,
    pub span: Span,
}
