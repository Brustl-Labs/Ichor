use ichor_span::Span;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    #[default]
    Private,
    Public,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Function(FnDef),
    ExternFn(ExternFnDecl),
    Static(StaticDef),
    Struct(StructDef),
    Enum(EnumDef),
    Trait(TraitDef),
    Impl(ImplDef),
    TraitImpl(TraitImplDef),
    Mod(ModDecl),
    Import(ImportDecl),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MarkerTrait {
    Send,
    Sync,
}

impl std::fmt::Display for MarkerTrait {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MarkerTrait::Send => write!(f, "Send"),
            MarkerTrait::Sync => write!(f, "Sync"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitImplDef {
    pub is_unsafe: bool,
    pub is_negative: bool,
    pub trait_kind: MarkerTrait,
    pub target_type: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModDecl {
    pub visibility: Visibility,
    pub name: String,
    /// `None` for out-of-line `mod foo;`, `Some(items)` for inline `mod foo { ... }`.
    pub items: Option<Vec<Item>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDef {
    pub visibility: Visibility,
    pub name: String,
    pub type_params: Vec<String>,
    pub variants: Vec<EnumVariantDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumVariantDef {
    pub name: String,
    pub fields: EnumVariantFields,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EnumVariantFields {
    Unit,
    Tuple(Vec<TypeExpr>),
    Struct(Vec<FieldDef>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitDef {
    pub visibility: Visibility,
    pub name: String,
    pub type_params: Vec<String>,
    pub methods: Vec<TraitMethodDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethodDef {
    pub name: String,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub default_body: Option<Block>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDef {
    pub type_params: Vec<String>,
    pub trait_name: Option<String>,
    pub target_type: TypeExpr,
    pub methods: Vec<FnDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternFnDecl {
    pub abi: String,
    pub name: String,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticDef {
    pub visibility: Visibility,
    pub name: String,
    pub mutable: bool,
    pub ty: TypeExpr,
    pub init: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub attrs: Vec<Attribute>,
    pub path: Vec<String>,
    /// Optional explicit symbol list for `use a::b::{x, y};`
    pub symbols: Vec<String>,
    pub span: Span,
}

impl ImportDecl {
    /// Returns true if this import is marked as test-only (`#[cfg(test)]` or `#[test]`).
    pub fn is_test_only(&self) -> bool {
        self.attrs.iter().any(|a| {
            a.name == "test"
                || (a.name == "cfg" && a.args.iter().any(|arg| arg == "test"))
        })
    }
}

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
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub visibility: Visibility,
    pub name: String,
    pub type_params: Vec<String>,
    pub attrs: StructAttrs,
    pub fields: Vec<FieldDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
    pub visibility: Visibility,
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<String>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GenericParam {
    pub name: String,
    pub bounds: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDef {
    pub visibility: Visibility,
    pub attrs: Vec<Attribute>,
    pub is_unsafe: bool,
    pub is_async: bool,
    pub name: String,
    pub type_params: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub body: Block,
    pub span: Span,
}

impl FnDef {
    /// Returns true if this function is annotated with `#[test]`.
    pub fn is_test(&self) -> bool {
        self.attrs.iter().any(|a| a.name == "test")
    }

    /// Returns true if this function is annotated with `#[should_panic]`.
    pub fn is_should_panic(&self) -> bool {
        self.attrs.iter().any(|a| a.name == "should_panic")
    }

    /// Returns the optional expected panic substring from `#[should_panic(expected = "...")]`.
    pub fn should_panic_expected(&self) -> Option<&str> {
        for attr in &self.attrs {
            if attr.name == "should_panic" {
                for arg in &attr.args {
                    if let Some(rest) = arg.strip_prefix("expected=") {
                        return Some(rest);
                    }
                }
            }
        }
        None
    }

    // SAFETY-REVIEW: doc comment referencing the Ichor test attribute, not a skipped Rust test
    /// Returns true if this function is annotated with `#[ignore]`.
    pub fn is_ignored(&self) -> bool {
        self.attrs.iter().any(|a| a.name == "ignore")
    }

    /// Returns true if this function should be stripped from non-test builds (`#[test]` or `#[cfg(test)]`).
    pub fn is_test_only(&self) -> bool {
        self.attrs.iter().any(|a| {
            a.name == "test"
                || (a.name == "cfg" && a.args.iter().any(|arg| arg == "test"))
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub mutable: bool,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    pub kind: TypeExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeExprKind {
    Named(String),
    Generic { name: String, args: Vec<TypeExpr> },
    Unit,
    Ref { mutable: bool, inner: Box<TypeExpr> },
    RawPtr { mutable: bool, inner: Box<TypeExpr> },
    Box(Box<TypeExpr>),
    Array { elem: Box<TypeExpr>, len: usize },
    Simd { elem: Box<TypeExpr>, lanes: usize },
    FnPtr { params: Vec<TypeExpr>, ret: Box<TypeExpr> },
    /// Poisoned type node emitted during parser error recovery.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail_expr: Option<Box<Expr>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Let {
        name: String,
        mutable: bool,
        ty: Option<TypeExpr>,
        init: Expr,
    },
    Assign {
        target: Expr,
        value: Expr,
    },
    Expr(Expr),
    If {
        cond: Expr,
        then_block: Block,
        else_block: Option<Block>,
    },
    While {
        cond: Expr,
        body: Block,
    },
    Scope {
        body: Block,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    /// Poisoned statement node emitted during parser error recovery.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub id: usize,
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EnumVariantInit {
    Unit,
    Tuple(Vec<Expr>),
    Struct(Vec<(String, Expr)>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Wildcard(Span),
    Ident {
        name: String,
        mutable: bool,
        span: Span,
    },
    IntLit(i64, Span),
    BoolLit(bool, Span),
    StringLit(String, Span),
    Variant {
        enum_name: Option<String>,
        variant: String,
        subpatterns: Vec<Pattern>,
        span: Span,
    },
    Or(Vec<Pattern>, Span),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClosureParam {
    pub name: String,
    pub ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    IntLit(i64),
    FloatLit(f64),
    BoolLit(bool),
    StringLit(String),
    UnitLit,
    Ident(String),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Borrow {
        mutable: bool,
        expr: Box<Expr>,
    },
    Deref(Box<Expr>),
    Call {
        callee: String,
        type_args: Vec<TypeExpr>,
        args: Vec<Expr>,
    },
    CallExpr {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    MethodCall {
        receiver: Box<Expr>,
        method: String,
        args: Vec<Expr>,
    },
    PathCall {
        path: Vec<String>,
        args: Vec<Expr>,
    },
    SimdAssociatedCall {
        ty: TypeExpr,
        method: String,
        args: Vec<Expr>,
    },
    StructLit {
        name: String,
        type_args: Vec<TypeExpr>,
        fields: Vec<(String, Expr)>,
    },
    EnumVariant {
        enum_name: Option<String>,
        variant: String,
        fields: EnumVariantInit,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Try(Box<Expr>),
    Closure {
        params: Vec<ClosureParam>,
        return_type: Option<TypeExpr>,
        body: Box<Expr>,
    },
    BlockExpr(Block),
    IfExpr {
        cond: Box<Expr>,
        then_block: Block,
        else_block: Option<Block>,
    },
    FieldAccess {
        base: Box<Expr>,
        field: String,
    },
    ArrayLit(Vec<Expr>),
    ArrayRepeat {
        value: Box<Expr>,
        len: usize,
    },
    Index {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    Cast {
        expr: Box<Expr>,
        ty: TypeExpr,
    },
    UnsafeBlock(Block),
    Await(Box<Expr>),
    /// Poisoned expression node emitted during parser error recovery.
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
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
