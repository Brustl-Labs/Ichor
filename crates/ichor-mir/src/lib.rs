use std::collections::HashMap;
use std::fmt;

use ichor_ast::*;
use ichor_typeck::{StructInfo, Type, TypedProgram};

pub type LocalId = usize;
pub type BlockId = usize;

#[derive(Debug, Clone)]
pub struct MirProgram {
    pub structs: Vec<StructInfo>,
    pub functions: Vec<MirFunction>,
}

#[derive(Debug, Clone)]
pub struct MirFunction {
    pub name: String,
    pub params: Vec<LocalId>,
    pub return_type: Type,
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<BasicBlock>,
}

#[derive(Debug, Clone)]
pub struct LocalDecl {
    pub id: LocalId,
    pub name: String,
    pub ty: Type,
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: BlockId,
    pub stmts: Vec<MirStmt>,
    pub terminator: Terminator,
}

#[derive(Debug, Clone)]
pub enum MirStmt {
    Assign(Place, Rvalue),
    Call {
        dest: Option<LocalId>,
        callee: String,
        args: Vec<Operand>,
    },
    Drop(LocalId),
}

#[derive(Debug, Clone)]
pub enum Place {
    Local(LocalId),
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
    },
}

#[derive(Debug, Clone)]
pub enum Operand {
    ConstInt(i64, Type),
    ConstFloat(f64),
    ConstBool(bool),
    Unit,
    Copy(Place),
    Move(LocalId),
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
}

pub fn lower_program(program: &Program, typed: &TypedProgram) -> MirProgram {
    let mut structs: Vec<StructInfo> = typed.structs.values().cloned().collect();
    structs.sort_by(|a, b| a.name.cmp(&b.name));

    let fns: Vec<&FnDef> = program
        .items
        .iter()
        .filter_map(|it| match it {
            Item::Function(f) => Some(f),
            _ => None,
        })
        .collect();

    let functions: Vec<MirFunction> = if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = (fns.len() + num_threads - 1) / num_threads;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|f| lower_fn(f, typed))
                        .collect::<Vec<_>>()
                }));
            }
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        })
    } else {
        fns.iter().map(|f| lower_fn(f, typed)).collect()
    };

    MirProgram { structs, functions }
}

/// Performs constant folding and dead-branch simplification on MIR.
pub fn optimize_mir(mir: &mut MirProgram) {
    for func in &mut mir.functions {
        for bb in &mut func.blocks {
            for stmt in &mut bb.stmts {
                if let MirStmt::Assign(_, rval) = stmt {
                    fold_rvalue(rval);
                }
            }
            if let Terminator::Branch {
                cond: Operand::ConstBool(b),
                then_bb,
                else_bb,
            } = bb.terminator
            {
                bb.terminator = Terminator::Goto(if b { then_bb } else { else_bb });
            }
        }
    }
}

fn fold_rvalue(rval: &mut Rvalue) {
    match rval {
        Rvalue::Unary(op, Operand::ConstInt(v, ty)) => {
            if matches!(op, UnaryOp::Neg) {
                *rval = Rvalue::Use(Operand::ConstInt(v.wrapping_neg(), ty.clone()));
            }
        }
        Rvalue::Unary(UnaryOp::Not, Operand::ConstBool(b)) => {
            *rval = Rvalue::Use(Operand::ConstBool(!*b));
        }
        Rvalue::Unary(UnaryOp::Neg, Operand::ConstFloat(f)) => {
            *rval = Rvalue::Use(Operand::ConstFloat(-*f));
        }
        Rvalue::Binary(op, Operand::ConstInt(a, ty), Operand::ConstInt(b, _)) => {
            let folded = match op {
                BinaryOp::Add => Some(Operand::ConstInt(a.wrapping_add(*b), ty.clone())),
                BinaryOp::Sub => Some(Operand::ConstInt(a.wrapping_sub(*b), ty.clone())),
                BinaryOp::Mul => Some(Operand::ConstInt(a.wrapping_mul(*b), ty.clone())),
                BinaryOp::Div if *b != 0 => Some(Operand::ConstInt(a.wrapping_div(*b), ty.clone())),
                BinaryOp::Rem if *b != 0 => Some(Operand::ConstInt(a.wrapping_rem(*b), ty.clone())),
                BinaryOp::Eq => Some(Operand::ConstBool(a == b)),
                BinaryOp::Ne => Some(Operand::ConstBool(a != b)),
                BinaryOp::Lt => Some(Operand::ConstBool(a < b)),
                BinaryOp::Le => Some(Operand::ConstBool(a <= b)),
                BinaryOp::Gt => Some(Operand::ConstBool(a > b)),
                BinaryOp::Ge => Some(Operand::ConstBool(a >= b)),
                BinaryOp::BitAnd => Some(Operand::ConstInt(*a & *b, ty.clone())),
                BinaryOp::BitOr => Some(Operand::ConstInt(*a | *b, ty.clone())),
                BinaryOp::BitXor => Some(Operand::ConstInt(*a ^ *b, ty.clone())),
                _ => None,
            };
            if let Some(opnd) = folded {
                *rval = Rvalue::Use(opnd);
            }
        }
        Rvalue::Binary(op, Operand::ConstBool(a), Operand::ConstBool(b)) => {
            let folded = match op {
                BinaryOp::And => Some(Operand::ConstBool(*a && *b)),
                BinaryOp::Or => Some(Operand::ConstBool(*a || *b)),
                BinaryOp::Eq => Some(Operand::ConstBool(a == b)),
                BinaryOp::Ne => Some(Operand::ConstBool(a != b)),
                _ => None,
            };
            if let Some(opnd) = folded {
                *rval = Rvalue::Use(opnd);
            }
        }
        _ => {}
    }
}

struct LoopTargets {
    continue_bb: BlockId,
    break_bb: BlockId,
    scope_depth: usize,
}

struct MirBuilder<'a> {
    typed: &'a TypedProgram,
    locals: Vec<LocalDecl>,
    blocks: Vec<BasicBlock>,
    current_bb: BlockId,
    /// Stack of lexical scopes: var_name -> LocalId
    scopes: Vec<HashMap<String, LocalId>>,
    /// Locals in each scope that own heap resources and need RAII Drop on exit
    scope_drops: Vec<Vec<LocalId>>,
    /// Tracks whether a droppable local is still live (not moved)
    live_drops: HashMap<LocalId, bool>,
    loop_stack: Vec<LoopTargets>,
}

fn lower_fn(f: &FnDef, typed: &TypedProgram) -> MirFunction {
    let sig = &typed.functions[&f.name];
    let mut b = MirBuilder {
        typed,
        locals: Vec::new(),
        blocks: Vec::new(),
        current_bb: 0,
        scopes: vec![HashMap::new()],
        scope_drops: vec![Vec::new()],
        live_drops: HashMap::new(),
        loop_stack: Vec::new(),
    };
    b.current_bb = b.new_block();

    let mut params = Vec::new();
    for (pname, _, pty) in &sig.params {
        let lid = b.alloc_local(pname.clone(), pty.clone());
        params.push(lid);
        b.scopes[0].insert(pname.clone(), lid);
        if pty.needs_drop(&typed.structs) {
            b.scope_drops[0].push(lid);
            b.live_drops.insert(lid, true);
        }
    }

    let tail_val = b.lower_block(&f.body);
    if !b.is_current_terminated() {
        b.emit_drops_from_depth(0);
        if let Some(val) = tail_val {
            b.terminate(Terminator::Return(Some(val)));
        } else if sig.return_type == Type::Unit {
            b.terminate(Terminator::Return(None));
        } else {
            b.terminate(Terminator::Unreachable);
        }
    }

    MirFunction {
        name: f.name.clone(),
        params,
        return_type: sig.return_type.clone(),
        locals: b.locals,
        blocks: b.blocks,
    }
}

impl<'a> MirBuilder<'a> {
    fn alloc_local(&mut self, name: String, ty: Type) -> LocalId {
        let id = self.locals.len();
        self.locals.push(LocalDecl { id, name, ty });
        id
    }

    fn alloc_temp(&mut self, ty: Type) -> LocalId {
        let id = self.locals.len();
        self.locals.push(LocalDecl {
            id,
            name: format!("_t{}", id),
            ty,
        });
        id
    }

    fn new_block(&mut self) -> BlockId {
        let id = self.blocks.len();
        self.blocks.push(BasicBlock {
            id,
            stmts: Vec::new(),
            terminator: Terminator::Unreachable,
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

    fn emit_drops_for_top_scope(&mut self) {
        if let Some(drops) = self.scope_drops.last().cloned() {
            for lid in drops.into_iter().rev() {
                if self.live_drops.get(&lid).copied().unwrap_or(false) {
                    self.push_stmt(MirStmt::Drop(lid));
                    self.live_drops.insert(lid, false);
                }
            }
        }
    }

    fn emit_drops_from_depth(&mut self, min_depth: usize) {
        let depth = self.scope_drops.len();
        for d in (min_depth..depth).rev() {
            let drops = self.scope_drops[d].clone();
            for lid in drops.into_iter().rev() {
                if self.live_drops.get(&lid).copied().unwrap_or(false) {
                    self.push_stmt(MirStmt::Drop(lid));
                }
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
            StmtKind::Let { name, init, .. } => {
                let ty = self
                    .typed
                    .expr_types
                    .get(&init.id)
                    .cloned()
                    .unwrap_or(Type::Unit);
                let val = self.lower_expr(init);
                let lid = self.alloc_local(name.clone(), ty.clone());
                self.push_stmt(MirStmt::Assign(Place::Local(lid), Rvalue::Use(val)));
                if let Some(scope) = self.scopes.last_mut() {
                    scope.insert(name.clone(), lid);
                }
                if ty.needs_drop(&self.typed.structs) {
                    if let Some(sd) = self.scope_drops.last_mut() {
                        sd.push(lid);
                    }
                    self.live_drops.insert(lid, true);
                }
            }
            StmtKind::Assign { target, value } => {
                let val = self.lower_expr(value);
                // If reassigning a live droppable local, drop old value first
                if let ExprKind::Ident(name) = &target.kind {
                    if let Some(lid) = self.lookup_var(name) {
                        if self.live_drops.get(&lid).copied().unwrap_or(false) {
                            self.push_stmt(MirStmt::Drop(lid));
                        }
                        if self.locals[lid].ty.needs_drop(&self.typed.structs) {
                            self.live_drops.insert(lid, true);
                        }
                    }
                }
                let place = self.lower_place(target);
                self.push_stmt(MirStmt::Assign(place, Rvalue::Use(val)));
            }
            StmtKind::Expr(e) => {
                self.lower_expr(e);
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

                let saved_live = self.live_drops.clone();

                self.current_bb = then_bb;
                self.lower_block(then_block);
                if !self.is_current_terminated() {
                    self.terminate(Terminator::Goto(join_bb));
                }
                let then_live = self.live_drops.clone();

                self.current_bb = else_bb;
                self.live_drops = saved_live;
                if let Some(eb) = else_block {
                    self.lower_block(eb);
                }
                if !self.is_current_terminated() {
                    self.terminate(Terminator::Goto(join_bb));
                }

                // Conservative merge for live_drops
                for (k, v) in then_live {
                    if !v {
                        self.live_drops.insert(k, false);
                    }
                }

                self.current_bb = join_bb;
            }
            StmtKind::While { cond, body } => {
                let cond_bb = self.new_block();
                let body_bb = self.new_block();
                let exit_bb = self.new_block();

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
                    self.terminate(Terminator::Goto(cond_bb));
                }

                self.loop_stack.pop();
                self.current_bb = exit_bb;
            }
            StmtKind::Return(opt_expr) => {
                let val = opt_expr.as_ref().map(|e| self.lower_expr(e));
                self.emit_drops_from_depth(0);
                self.terminate(Terminator::Return(val));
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
        }
    }

    fn lower_place(&mut self, expr: &Expr) -> Place {
        match &expr.kind {
            ExprKind::Ident(name) => {
                let lid = self.lookup_var(name).expect("resolved variable");
                Place::Local(lid)
            }
            ExprKind::Deref(inner) => {
                let op = self.lower_expr_no_move(inner);
                match op {
                    Operand::Copy(Place::Local(lid)) | Operand::Move(lid) => Place::Deref(lid),
                    other => {
                        let ty = self
                            .typed
                            .expr_types
                            .get(&inner.id)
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
                    .get(&base.id)
                    .cloned()
                    .unwrap_or(Type::Unit);
                let (struct_name, through_ptr) = match &base_ty {
                    Type::Struct(n) => (n.clone(), false),
                    Type::Ref { inner, .. } | Type::Box(inner) => match inner.as_ref() {
                        Type::Struct(n) => (n.clone(), true),
                        _ => (String::new(), true),
                    },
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
                    .get(&base.id)
                    .cloned()
                    .unwrap_or(Type::Unit);
                let through_ptr = matches!(base_ty, Type::Ref { .. });
                let base_place = self.lower_place(base);
                let idx_op = self.lower_expr(index);
                Place::Index {
                    base: Box::new(base_place),
                    index: Box::new(idx_op),
                    through_ptr,
                }
            }
            _ => {
                let ty = self
                    .typed
                    .expr_types
                    .get(&expr.id)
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
        if let ExprKind::Ident(name) = &expr.kind {
            let lid = self.lookup_var(name).expect("resolved variable");
            return Operand::Copy(Place::Local(lid));
        }
        self.lower_expr(expr)
    }

    fn lower_expr(&mut self, expr: &Expr) -> Operand {
        let ty = self
            .typed
            .expr_types
            .get(&expr.id)
            .cloned()
            .unwrap_or(Type::Unit);

        match &expr.kind {
            ExprKind::IntLit(v) => Operand::ConstInt(*v, ty),
            ExprKind::FloatLit(v) => Operand::ConstFloat(*v),
            ExprKind::BoolLit(b) => Operand::ConstBool(*b),
            ExprKind::UnitLit => Operand::Unit,
            ExprKind::Ident(name) => {
                let lid = self.lookup_var(name).expect("resolved variable");
                if self.locals[lid].ty.is_copy() {
                    Operand::Copy(Place::Local(lid))
                } else {
                    // Ownership transfers out; do not drop at original owner's scope exit
                    self.live_drops.insert(lid, false);
                    Operand::Move(lid)
                }
            }
            ExprKind::Unary { op, expr: inner } => {
                let val = self.lower_expr(inner);
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Unary(*op, val),
                ));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let l = self.lower_expr(lhs);
                let r = self.lower_expr(rhs);
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Binary(*op, l, r),
                ));
                Operand::Copy(Place::Local(tmp))
            }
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
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Use(Operand::Copy(place)),
                ));
                Operand::Copy(Place::Local(tmp))
            }
            ExprKind::Call { callee, args } => {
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
                let lowered_args: Vec<Operand> = args.iter().map(|a| self.lower_expr(a)).collect();
                if ty == Type::Unit {
                    self.push_stmt(MirStmt::Call {
                        dest: None,
                        callee: callee.clone(),
                        args: lowered_args,
                    });
                    Operand::Unit
                } else {
                    let is_copy = ty.is_copy();
                    let tmp = self.alloc_temp(ty);
                    self.push_stmt(MirStmt::Call {
                        dest: Some(tmp),
                        callee: callee.clone(),
                        args: lowered_args,
                    });
                    if is_copy {
                        Operand::Copy(Place::Local(tmp))
                    } else {
                        Operand::Move(tmp)
                    }
                }
            }
            ExprKind::StructLit { name, fields } => {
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
                let tmp = self.alloc_temp(ty);
                self.push_stmt(MirStmt::Assign(
                    Place::Local(tmp),
                    Rvalue::Use(Operand::Copy(place)),
                ));
                Operand::Copy(Place::Local(tmp))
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
