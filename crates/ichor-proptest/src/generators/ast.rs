//! Bounded-depth composable generators for valid and invalid `.ichor` ASTs.
//!
//! Guarantees bounded AST depth and bounded allocation sizes to prevent stack
//! overflows or OOM crashes in CI.

use ichor_ast::*;
use ichor_span::Span;

use crate::generators::{gen_ident, gen_type_ident};
use crate::prng::TestRng;
use crate::strategy::{CandidateTree, Strategy};

const DUMMY_SPAN: Span = Span { start: 0, end: 0 };

/// Bounds controlling generated AST complexity.
#[derive(Debug, Clone, Copy)]
pub struct AstGenConfig {
    pub max_items: usize,
    pub max_fields: usize,
    pub max_params: usize,
    pub max_stmts: usize,
    pub max_block_depth: usize,
    pub max_expr_depth: usize,
    pub max_type_depth: usize,
    pub max_array_len: usize,
}

impl Default for AstGenConfig {
    fn default() -> Self {
        Self {
            max_items: 4,
            max_fields: 4,
            max_params: 4,
            max_stmts: 6,
            max_block_depth: 2,
            max_expr_depth: 3,
            max_type_depth: 2,
            max_array_len: 16,
        }
    }
}

/// Strategy generating bounded valid `.ichor` [`Program`] ASTs with shrinking.
#[derive(Debug, Clone, Copy)]
pub struct ProgramAstStrategy {
    pub config: AstGenConfig,
}

impl Default for ProgramAstStrategy {
    fn default() -> Self {
        Self {
            config: AstGenConfig::default(),
        }
    }
}

fn shrink_program(prog: &Program) -> Vec<Program> {
    let mut cands = Vec::new();
    // 1. Try dropping one top-level item at a time.
    if prog.items.len() > 1 {
        for i in 0..prog.items.len() {
            let mut items = prog.items.clone();
            items.remove(i);
            cands.push(Program { items });
        }
    }
    // 2. Try shrinking function bodies by removing statements or dropping tail_expr.
    for (idx, item) in prog.items.iter().enumerate() {
        if let Item::Function(f) = item {
            if !f.body.stmts.is_empty() {
                let mut smaller_f = f.clone();
                smaller_f.body.stmts.pop();
                let mut items = prog.items.clone();
                items[idx] = Item::Function(smaller_f);
                cands.push(Program { items });
            }
            if f.body.tail_expr.is_some() {
                let mut smaller_f = f.clone();
                smaller_f.body.tail_expr = None;
                let mut items = prog.items.clone();
                items[idx] = Item::Function(smaller_f);
                cands.push(Program { items });
            }
        }
    }
    cands
}

impl Strategy for ProgramAstStrategy {
    type Value = Program;
    type Tree = CandidateTree<Program>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let prog = gen_program(rng, &self.config);
        CandidateTree::new(prog, shrink_program)
    }
}

fn gen_program(rng: &mut TestRng, cfg: &AstGenConfig) -> Program {
    let num_items = rng.gen_inclusive_usize(1, cfg.max_items.max(1));
    let mut items = Vec::with_capacity(num_items);
    for i in 0..num_items {
        if rng.next_ratio(1, 3) {
            items.push(Item::Struct(gen_struct(rng, cfg, i)));
        } else {
            items.push(Item::Function(gen_fn(rng, cfg, i)));
        }
    }
    Program { items }
}

fn gen_struct(rng: &mut TestRng, cfg: &AstGenConfig, idx: usize) -> StructDef {
    let name = format!("{}_{}", gen_type_ident(rng), idx);
    let n_fields = rng.gen_inclusive_usize(0, cfg.max_fields);
    let mut fields = Vec::with_capacity(n_fields);
    for f_idx in 0..n_fields {
        fields.push(FieldDef {
            visibility: Visibility::Private,
            name: format!("f_{}", f_idx),
            ty: gen_type(rng, cfg.max_type_depth, cfg.max_array_len),
            span: DUMMY_SPAN,
        });
    }
    StructDef {
        visibility: Visibility::Private,
        name,
        generics: Vec::new(),
        attrs: StructAttrs::default(),
        kind: StructKind::Named,
        fields,
        span: DUMMY_SPAN,
    }
}

fn gen_fn(rng: &mut TestRng, cfg: &AstGenConfig, idx: usize) -> FnDef {
    let name = format!("{}_{}", gen_ident(rng), idx);
    let n_params = rng.gen_inclusive_usize(0, cfg.max_params);
    let mut params = Vec::with_capacity(n_params);
    for p_idx in 0..n_params {
        let mutable = rng.next_bool();
        params.push(Param {
            name: format!("p_{}", p_idx),
            mutable,
            mode: if mutable { ParamMode::Mut } else { ParamMode::Borrow },
            ty: gen_type(rng, cfg.max_type_depth, cfg.max_array_len),
            span: DUMMY_SPAN,
        });
    }
    let return_type = if rng.next_bool() {
        Some(gen_type(rng, cfg.max_type_depth, cfg.max_array_len))
    } else {
        None
    };
    let body = gen_block(rng, cfg, cfg.max_block_depth);
    FnDef {
        visibility: Visibility::Private,
        attrs: Vec::new(),
        is_const: false,
        is_unsafe: false,
        is_async: false,
        name,
        generics: Vec::new(),
        params,
        return_type,
        fails: Vec::new(),
        needs: Vec::new(),
        where_bounds: Vec::new(),
        body,
        span: DUMMY_SPAN,
    }
}

pub fn gen_type(rng: &mut TestRng, depth: usize, max_array_len: usize) -> TypeExpr {
    let kind = if depth == 0 {
        match rng.gen_inclusive_usize(0, 5) {
            0 => TypeExprKind::Named("i64".into()),
            1 => TypeExprKind::Named("i32".into()),
            2 => TypeExprKind::Named("u64".into()),
            3 => TypeExprKind::Named("f64".into()),
            4 => TypeExprKind::Named("bool".into()),
            _ => TypeExprKind::Unit,
        }
    } else {
        match rng.gen_inclusive_usize(0, 6) {
            0..=2 => gen_type(rng, 0, max_array_len).kind,
            3 => TypeExprKind::Named(gen_type_ident(rng)),
            4 => TypeExprKind::Ref {
                mutable: rng.next_bool(),
                inner: Box::new(gen_type(rng, depth - 1, max_array_len)),
            },
            5 => TypeExprKind::Box(Box::new(gen_type(rng, depth - 1, max_array_len))),
            _ => TypeExprKind::Array {
                elem: Box::new(gen_type(rng, depth - 1, max_array_len)),
                len: rng.gen_inclusive_usize(1, max_array_len.max(1)),
            },
        }
    };
    TypeExpr {
        kind,
        span: DUMMY_SPAN,
    }
}

fn gen_block(rng: &mut TestRng, cfg: &AstGenConfig, depth: usize) -> Block {
    let n_stmts = rng.gen_inclusive_usize(0, cfg.max_stmts);
    let mut stmts = Vec::with_capacity(n_stmts);
    for _ in 0..n_stmts {
        stmts.push(gen_stmt(rng, cfg, depth));
    }
    let tail_expr = if rng.next_ratio(1, 3) {
        Some(Box::new(gen_expr(rng, cfg.max_expr_depth, cfg.max_array_len)))
    } else {
        None
    };
    Block {
        stmts,
        tail_expr,
        span: DUMMY_SPAN,
    }
}

fn gen_stmt(rng: &mut TestRng, cfg: &AstGenConfig, depth: usize) -> Stmt {
    let max_choice = if depth == 0 { 5 } else { 7 };
    let kind = match rng.gen_inclusive_usize(0, max_choice) {
        0 => StmtKind::Let {
            name: gen_ident(rng),
            mutable: rng.next_bool(),
            ty: if rng.next_bool() {
                Some(gen_type(rng, cfg.max_type_depth, cfg.max_array_len))
            } else {
                None
            },
            init: gen_expr(rng, cfg.max_expr_depth, cfg.max_array_len),
        },
        1 => StmtKind::Assign {
            target: gen_lvalue(rng, cfg.max_array_len),
            value: gen_expr(rng, cfg.max_expr_depth, cfg.max_array_len),
        },
        2 => StmtKind::Expr(gen_expr(rng, cfg.max_expr_depth, cfg.max_array_len)),
        3 => StmtKind::Return(if rng.next_bool() {
            Some(gen_expr(rng, cfg.max_expr_depth, cfg.max_array_len))
        } else {
            None
        }),
        4 => StmtKind::Break,
        5 => StmtKind::Continue,
        6 => StmtKind::If {
            cond: gen_expr(rng, cfg.max_expr_depth.min(2), cfg.max_array_len),
            then_block: gen_block(rng, cfg, depth - 1),
            else_block: if rng.next_bool() {
                Some(gen_block(rng, cfg, depth - 1))
            } else {
                None
            },
        },
        _ => StmtKind::While {
            cond: gen_expr(rng, cfg.max_expr_depth.min(2), cfg.max_array_len),
            body: gen_block(rng, cfg, depth - 1),
        },
    };
    Stmt {
        kind,
        span: DUMMY_SPAN,
    }
}

fn gen_lvalue(rng: &mut TestRng, max_array_len: usize) -> Expr {
    let base = Expr {
        module_id: ModuleId::ROOT,
        id: LocalExprId(0),
        kind: ExprKind::Ident(gen_ident(rng)),
        span: DUMMY_SPAN,
    };
    match rng.gen_inclusive_usize(0, 3) {
        0 => base,
        1 => Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(0),
            kind: ExprKind::FieldAccess {
                base: Box::new(base),
                field: gen_ident(rng),
            },
            span: DUMMY_SPAN,
        },
        2 => Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(0),
            kind: ExprKind::Index {
                base: Box::new(base),
                index: Box::new(gen_expr(rng, 1, max_array_len)),
            },
            span: DUMMY_SPAN,
        },
        _ => Expr {
            module_id: ModuleId::ROOT,
            id: LocalExprId(0),
            kind: ExprKind::Deref(Box::new(base)),
            span: DUMMY_SPAN,
        },
    }
}

pub fn gen_expr(rng: &mut TestRng, depth: usize, max_array_len: usize) -> Expr {
    let kind = if depth == 0 {
        match rng.gen_inclusive_usize(0, 4) {
            0 => ExprKind::IntLit(rng.gen_inclusive_i64(0, 100_000)),
            1 => {
                let whole = rng.gen_inclusive_usize(0, 1000);
                let frac = rng.gen_inclusive_usize(0, 99);
                let v: f64 = format!("{}.{}", whole, frac).parse().unwrap();
                ExprKind::FloatLit(v)
            }
            2 => ExprKind::BoolLit(rng.next_bool()),
            3 => ExprKind::UnitLit,
            _ => ExprKind::Ident(gen_ident(rng)),
        }
    } else {
        match rng.gen_inclusive_usize(0, 11) {
            0 => gen_expr(rng, 0, max_array_len).kind,
            1 => ExprKind::Unary {
                op: if rng.next_bool() {
                    UnaryOp::Neg
                } else {
                    UnaryOp::Not
                },
                expr: Box::new(gen_expr(rng, depth - 1, max_array_len)),
            },
            2..=3 => {
                let op = *rng.choose(&[
                    BinaryOp::Add,
                    BinaryOp::Sub,
                    BinaryOp::Mul,
                    BinaryOp::Div,
                    BinaryOp::Rem,
                    BinaryOp::Eq,
                    BinaryOp::Ne,
                    BinaryOp::Lt,
                    BinaryOp::Le,
                    BinaryOp::Gt,
                    BinaryOp::Ge,
                    BinaryOp::And,
                    BinaryOp::Or,
                    BinaryOp::BitAnd,
                    BinaryOp::BitOr,
                    BinaryOp::BitXor,
                    BinaryOp::Shl,
                    BinaryOp::Shr,
                ]);
                ExprKind::Binary {
                    op,
                    lhs: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                    rhs: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                }
            }
            4 => ExprKind::Borrow {
                mutable: rng.next_bool(),
                expr: Box::new(gen_expr(rng, depth - 1, max_array_len)),
            },
            5 => ExprKind::Deref(Box::new(gen_expr(rng, depth - 1, max_array_len))),
            6 => {
                let argc = rng.gen_inclusive_usize(0, 3);
                let args = (0..argc)
                    .map(|_| gen_expr(rng, depth - 1, max_array_len))
                    .collect();
                ExprKind::Call {
                    callee: gen_ident(rng),
                    type_args: Vec::new(),
                    args,
                }
            }
            7 => {
                let nfields = rng.gen_inclusive_usize(0, 3);
                let fields = (0..nfields)
                    .map(|i| (format!("f_{}", i), gen_expr(rng, depth - 1, max_array_len)))
                    .collect();
                ExprKind::StructLit {
                    name: gen_type_ident(rng),
                    type_args: Vec::new(),
                    fields,
                }
            }
            8 => ExprKind::FieldAccess {
                base: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                field: gen_ident(rng),
            },
            9 => {
                let n = rng.gen_inclusive_usize(0, 4);
                let items = (0..n)
                    .map(|_| gen_expr(rng, depth - 1, max_array_len))
                    .collect();
                ExprKind::ArrayLit(items)
            }
            10 => ExprKind::ArrayRepeat {
                value: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                len: rng.gen_inclusive_usize(1, max_array_len.max(1)),
            },
            _ => {
                if rng.next_bool() {
                    ExprKind::Index {
                        base: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                        index: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                    }
                } else {
                    ExprKind::Cast {
                        expr: Box::new(gen_expr(rng, depth - 1, max_array_len)),
                        ty: gen_type(rng, 0, max_array_len),
                    }
                }
            }
        }
    };
    Expr {
        module_id: ModuleId::ROOT,
        id: LocalExprId(0),
        kind,
        span: DUMMY_SPAN,
    }
}

/// Strategy generating syntactically invalid `.ichor` source snippets (that lex cleanly
/// or partially) to ensure the parser never panics or loops forever on malformed input.
#[derive(Debug, Clone, Copy)]
pub struct InvalidSyntaxStrategy;

fn shrink_invalid_src(s: &String) -> Vec<String> {
    if s.len() <= 2 {
        return Vec::new();
    }
    let mid = s.len() / 2;
    let mut out = Vec::new();
    if s.is_char_boundary(mid) {
        out.push(s[..mid].to_string());
        out.push(s[mid..].to_string());
    }
    out
}

impl Strategy for InvalidSyntaxStrategy {
    type Value = String;
    type Tree = CandidateTree<String>;

    fn new_tree(&self, rng: &mut TestRng) -> Self::Tree {
        let name = gen_ident(rng);
        let s = match rng.gen_inclusive_usize(0, 7) {
            0 => format!("fn {}(x: i64 {{ return x; }}", name), // missing `)`
            1 => format!("fn {}() -> {{ let a = 1; }}", name),  // missing return type
            2 => format!("struct {} {{ a: i64, b: }}", gen_type_ident(rng)), // missing field type
            3 => format!("fn {}() {{ let = 42; }}", name),      // missing binding ident
            4 => format!("fn {}() {{ if true {{ let x = 1; }} else }}", name), // dangling else
            5 => format!("fn {}() {{ let a: [i64; -5] = [0; 5]; }}", name), // negative array len
            6 => format!("let top_level_not_allowed = {};", rng.gen_inclusive_i64(0, 100)),
            _ => format!("fn {}() {{ return (1 + / 2); }}", name), // malformed expr
        };
        CandidateTree::new(s, shrink_invalid_src)
    }
}
