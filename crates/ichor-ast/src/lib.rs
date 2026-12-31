use ichor_span::Span;

/// Stable identifier for a `.ichor` module within a compilation or query session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ModuleId(pub u32);

impl ModuleId {
    /// Default module ID used for single-file parses and tests.
    pub const ROOT: ModuleId = ModuleId(0);
    /// Reserved module ID for compiler-synthesized expressions (e.g. AST lowering).
    pub const SYNTHETIC: ModuleId = ModuleId(u32::MAX);
    /// Reserved module ID for built-in prelude expressions.
    pub const PRELUDE: ModuleId = ModuleId(u32::MAX - 1);
    /// Reserved module ID for generated test harness expressions.
    pub const TEST_HARNESS: ModuleId = ModuleId(u32::MAX - 2);
}

/// Module-local expression identifier allocated starting from 0 within each parsed module.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct LocalExprId(pub u32);

impl std::fmt::Display for ModuleId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::fmt::Display for LocalExprId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Globally unique composite expression key across all modules in a program.
pub type ExprKey = (ModuleId, LocalExprId);

#[derive(Debug, Clone, PartialEq)]
pub struct Program {
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    #[default]
    Private,
    Pub,
    PubPkg,
    PubSuper,
}

impl Visibility {
    pub fn is_public(&self) -> bool {
        !matches!(self, Visibility::Private)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ParamMode {
    #[default]
    Borrow,
    Mut,
    Move,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Function(FnDef),
    ExternFn(ExternFnDecl),
    Static(StaticDef),
    Const(ConstDef),
    Struct(StructDef),
    Enum(EnumDef),
    Trait(TraitDef),
    Impl(ImplDef),
    TraitImpl(TraitImplDef),
    Effect(EffectDef),
    TypeAlias(TypeAliasDef),
    Mod(ModDef),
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
    pub visibility: Visibility,
    pub name: String,
    pub mutable: bool,
    pub ty: TypeExpr,
    pub init: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConstDef {
    pub visibility: Visibility,
    pub name: String,
    pub ty: TypeExpr,
    pub init: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModDef {
    pub visibility: Visibility,
    pub name: String,
    pub items: Option<Vec<Item>>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeAliasDef {
    pub visibility: Visibility,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum ImportKind {
    #[default]
    Simple,
    Alias(String),
    Glob,
    Group(Vec<ImportDecl>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImportDecl {
    pub attrs: Vec<Attribute>,
    pub path: Vec<String>,
    pub kind: ImportKind,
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

    /// Returns explicit symbol names for grouped imports like `use a::b::{x, y};`.
    pub fn symbols(&self) -> Vec<String> {
        match &self.kind {
            ImportKind::Group(items) => items
                .iter()
                .filter_map(|d| d.path.last().cloned())
                .collect(),
            _ => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GenericParam {
    Type {
        name: String,
        bounds: Vec<Vec<String>>,
        span: Span,
    },
    Const {
        name: String,
        ty: TypeExpr,
        span: Span,
    },
}

impl GenericParam {
    pub fn name(&self) -> &str {
        match self {
            GenericParam::Type { name, .. } => name,
            GenericParam::Const { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeArg {
    Type(TypeExpr),
    ConstInt(i64),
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
    pub derives: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub enum StructKind {
    #[default]
    Named,
    Tuple(Vec<TypeExpr>),
    Unit,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructDef {
    pub visibility: Visibility,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub attrs: StructAttrs,
    pub kind: StructKind,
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
pub struct EnumDef {
    pub visibility: Visibility,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub attrs: StructAttrs,
    pub variants: Vec<VariantDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantDef {
    pub name: String,
    pub kind: VariantKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum VariantKind {
    Unit,
    Tuple(Vec<TypeExpr>),
    Struct(Vec<FieldDef>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitDef {
    pub visibility: Visibility,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub supertraits: Vec<Vec<String>>,
    pub assoc_types: Vec<String>,
    pub methods: Vec<TraitMethod>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TraitMethod {
    pub sig: FnSigDef,
    pub default_body: Option<Block>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImplDef {
    pub is_unsafe: bool,
    pub generics: Vec<GenericParam>,
    pub trait_ref: Option<TypeExpr>,
    pub target_type: TypeExpr,
    pub assoc_types: Vec<TypeAliasDef>,
    pub consts: Vec<ConstDef>,
    pub methods: Vec<FnDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EffectDef {
    pub visibility: Visibility,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub operations: Vec<FnSigDef>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnSigDef {
    pub attrs: Vec<Attribute>,
    pub visibility: Visibility,
    pub is_unsafe: bool,
    pub is_async: bool,
    pub is_const: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub fails: Vec<TypeExpr>,
    pub needs: Vec<Vec<String>>,
    pub where_bounds: Vec<(String, Vec<Vec<String>>)>,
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
    pub visibility: Visibility,
    pub is_unsafe: bool,
    pub is_async: bool,
    pub is_const: bool,
    pub name: String,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub return_type: Option<TypeExpr>,
    pub fails: Vec<TypeExpr>,
    pub needs: Vec<Vec<String>>,
    pub where_bounds: Vec<(String, Vec<Vec<String>>)>,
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
    pub mode: ParamMode,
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
    Path(Vec<String>),
    Generic {
        name: String,
        args: Vec<TypeArg>,
    },
    Unit,
    Tuple(Vec<TypeExpr>),
    Slice(Box<TypeExpr>),
    FnPtr {
        params: Vec<TypeExpr>,
        ret: Option<Box<TypeExpr>>,
        is_unsafe: bool,
    },
    Ref {
        mutable: bool,
        inner: Box<TypeExpr>,
    },
    RawPtr {
        mutable: bool,
        inner: Box<TypeExpr>,
    },
    Box(Box<TypeExpr>),
    Array {
        elem: Box<TypeExpr>,
        len: usize,
    },
    Simd {
        elem: Box<TypeExpr>,
        lanes: usize,
    },
    /// Poisoned type node emitted during parser error recovery.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    Wildcard,
    Binding {
        name: String,
        mutable: bool,
    },
    IntLit(i64),
    FloatLit(f64),
    CharLit(char),
    StringLit(String),
    BoolLit(bool),
    Range {
        start: i64,
        end: i64,
        inclusive: bool,
    },
    Or(Vec<Pattern>),
    Tuple(Vec<Pattern>),
    Slice(Vec<Pattern>),
    Path(Vec<String>),
    TupleVariant {
        path: Vec<String>,
        fields: Vec<Pattern>,
    },
    StructVariant {
        path: Vec<String>,
        fields: Vec<(String, Option<Pattern>)>,
        has_rest: bool,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pat: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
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
    LetPat {
        pat: Pattern,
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
    For {
        pat: Pattern,
        iter: Expr,
        body: Block,
    },
    Loop {
        body: Block,
    },
    Scope {
        body: Block,
    },
    Return(Option<Expr>),
    Break,
    BreakVal(Option<Expr>),
    Continue,
    /// Poisoned statement node emitted during parser error recovery.
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub module_id: ModuleId,
    pub id: LocalExprId,
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    #[inline]
    pub fn key(&self) -> ExprKey {
        (self.module_id, self.id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EnumVariantInit {
    Unit,
    Tuple(Vec<Expr>),
    Struct(Vec<(String, Expr)>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    IntLit(i64),
    FloatLit(f64),
    BoolLit(bool),
    CharLit(char),
    StringLit(String),
    StringInterp {
        parts: Vec<String>,
        exprs: Vec<Expr>,
    },
    UnitLit,
    Ident(String),
    PathExpr(Vec<String>),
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
    Move(Box<Expr>),
    MutArg(Box<Expr>),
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
        type_args: Vec<TypeArg>,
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
    FieldAccess {
        base: Box<Expr>,
        field: String,
    },
    Tuple(Vec<Expr>),
    TupleIndex {
        base: Box<Expr>,
        index: usize,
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
    Range {
        start: Box<Expr>,
        end: Box<Expr>,
        inclusive: bool,
    },
    Cast {
        expr: Box<Expr>,
        ty: TypeExpr,
    },
    Closure {
        params: Vec<(String, Option<TypeExpr>)>,
        body: Box<Expr>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    IfExpr {
        cond: Box<Expr>,
        then_block: Block,
        else_branch: Option<Box<Expr>>,
    },
    LoopExpr(Block),
    BlockExpr(Block),
    TryCatch {
        try_block: Block,
        catch_pat: Pattern,
        catch_block: Block,
    },
    Provide {
        bindings: Vec<(Vec<String>, Expr)>,
        body: Block,
    },
    TryOp(Box<Expr>),
    UnsafeBlock(Block),
    Await(Box<Expr>),
    /// Poisoned expression node emitted during parser error recovery.
    Error,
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
