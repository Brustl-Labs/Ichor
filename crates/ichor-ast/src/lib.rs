use ichor_span::Span;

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
    TraitImpl(TraitImplDef),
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
pub struct ExternFnDecl {
    pub abi: String,
    pub name: String,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StaticDef {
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
    pub name: String,
    pub attrs: StructAttrs,
    pub fields: Vec<FieldDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDef {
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
pub struct FnDef {
    pub attrs: Vec<Attribute>,
    pub is_unsafe: bool,
    pub is_async: bool,
    pub name: String,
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
    Unit,
    Ref { mutable: bool, inner: Box<TypeExpr> },
    RawPtr { mutable: bool, inner: Box<TypeExpr> },
    Box(Box<TypeExpr>),
    Array { elem: Box<TypeExpr>, len: usize },
    Simd { elem: Box<TypeExpr>, lanes: usize },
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
        args: Vec<Expr>,
    },
    SimdAssociatedCall {
        ty: TypeExpr,
        method: String,
        args: Vec<Expr>,
    },
    StructLit {
        name: String,
        fields: Vec<(String, Expr)>,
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
