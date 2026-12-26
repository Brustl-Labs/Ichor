use std::collections::HashMap;
use std::fmt;

use ichor_ast::*;
use ichor_span::{Diagnostic, Span};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Type {
    I64,
    I32,
    U64,
    F64,
    Bool,
    Unit,
    Struct(String),
    Ref { mutable: bool, inner: Box<Type> },
    Box(Box<Type>),
    Array { elem: Box<Type>, len: usize },
}

impl Type {
    pub fn is_copy(&self) -> bool {
        match self {
            Type::I64 | Type::I32 | Type::U64 | Type::F64 | Type::Bool | Type::Unit => true,
            Type::Ref { mutable: false, .. } => true,
            Type::Array { elem, .. } => elem.is_copy(),
            Type::Box(_) | Type::Struct(_) | Type::Ref { mutable: true, .. } => false,
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(self, Type::I64 | Type::I32 | Type::U64)
    }

    pub fn is_numeric(&self) -> bool {
        matches!(self, Type::I64 | Type::I32 | Type::U64 | Type::F64)
    }

    pub fn needs_drop(&self, structs: &HashMap<String, StructInfo>) -> bool {
        match self {
            Type::Box(_) => true,
            Type::Struct(name) => structs
                .get(name)
                .map(|s| s.fields.iter().any(|(_, ty)| ty.needs_drop(structs)))
                .unwrap_or(false),
            Type::Array { elem, .. } => elem.needs_drop(structs),
            _ => false,
        }
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Type::I64 => write!(f, "i64"),
            Type::I32 => write!(f, "i32"),
            Type::U64 => write!(f, "u64"),
            Type::F64 => write!(f, "f64"),
            Type::Bool => write!(f, "bool"),
            Type::Unit => write!(f, "()"),
            Type::Struct(s) => write!(f, "{}", s),
            Type::Ref { mutable: false, inner } => write!(f, "&{}", inner),
            Type::Ref { mutable: true, inner } => write!(f, "&mut {}", inner),
            Type::Box(inner) => write!(f, "Box<{}>", inner),
            Type::Array { elem, len } => write!(f, "[{}; {}]", elem, len),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StructInfo {
    pub name: String,
    pub attrs: StructAttrs,
    pub fields: Vec<(String, Type)>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct FnSig {
    pub name: String,
    pub params: Vec<(String, bool, Type)>,
    pub return_type: Type,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct TypedProgram {
    pub structs: HashMap<String, StructInfo>,
    pub functions: HashMap<String, FnSig>,
    pub expr_types: HashMap<usize, Type>,
}

pub fn check_program(program: &Program) -> Result<TypedProgram, Vec<Diagnostic>> {
    let (typed, errors) = check_program_impl(program, None, true);
    if errors.is_empty() {
        Ok(typed)
    } else {
        Err(errors)
    }
}

/// Lossy type checking that always returns the best-effort `TypedProgram` alongside all diagnostics.
pub fn check_program_lossy(program: &Program) -> (TypedProgram, Vec<Diagnostic>) {
    check_program_impl(program, None, false)
}

/// Lossy type checking that resolves all item signatures/structs in `program`, but only checks
/// bodies and reports diagnostics for items where `item_mask[idx]` is `true`.
pub fn check_program_lossy_filtered(
    program: &Program,
    item_mask: &[bool],
) -> (TypedProgram, Vec<Diagnostic>) {
    check_program_impl(program, Some(item_mask), false)
}

fn check_program_impl(
    program: &Program,
    item_mask: Option<&[bool]>,
    stop_after_pass1_errors: bool,
) -> (TypedProgram, Vec<Diagnostic>) {
    let mut structs = HashMap::new();
    let mut functions = HashMap::new();
    let mut errors = Vec::new();

    let should_report = |idx: usize| -> bool {
        item_mask
            .and_then(|m| m.get(idx).copied())
            .unwrap_or(true)
    };

    // Pass 1a: register struct names so fields can reference other structs
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Struct(s) = item {
            if structs.contains_key(&s.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0200",
                        format!("duplicate struct definition `{}`", s.name),
                        s.span,
                    ));
                }
            } else {
                structs.insert(
                    s.name.clone(),
                    StructInfo {
                        name: s.name.clone(),
                        attrs: s.attrs.clone(),
                        fields: Vec::new(),
                        span: s.span,
                    },
                );
            }
        }
    }

    // Pass 1b: resolve struct field types
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Struct(s) = item {
            let mut resolved_fields = Vec::new();
            for field in &s.fields {
                match resolve_type(&field.ty, &structs) {
                    Ok(ty) => resolved_fields.push((field.name.clone(), ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            if let Some(info) = structs.get_mut(&s.name) {
                info.fields = resolved_fields;
            }
        }
    }

    // Pass 1b.5: validate struct layout attributes (@layout(SoA), @repr(C), @align(N))
    for item in &program.items {
        if let Item::Struct(s) = item {
            if let Some(align) = s.attrs.align {
                if align == 0 || (align & (align - 1)) != 0 {
                    errors.push(Diagnostic::error(
                        "E0242",
                        format!(
                            "`@align({})` on struct `{}` requires a positive power-of-two alignment",
                            align, s.name
                        ),
                        s.span,
                    ));
                }
            }
            if s.attrs.layout_soa {
                if s.attrs.repr == ReprKind::C || s.attrs.repr == ReprKind::Packed {
                    errors.push(Diagnostic::error(
                        "E0240",
                        format!(
                            "struct `{}` cannot combine `@layout(SoA)` with `@repr({})`",
                            s.name,
                            if s.attrs.repr == ReprKind::C { "C" } else { "packed" }
                        ),
                        s.span,
                    ));
                }
                if let Some(info) = structs.get(&s.name) {
                    for (fname, fty) in &info.fields {
                        if type_violates_soa(&s.name, fty, &structs, &mut std::collections::HashSet::new()) {
                            errors.push(Diagnostic::error(
                                "E0241",
                                format!(
                                    "`@layout(SoA)` struct `{}` cannot contain reference or self-referential field `{}: {}`",
                                    s.name, fname, fty
                                ),
                                s.span,
                            ));
                        }
                    }
                }
            }
        }
    }

    // Pass 1c: resolve function signatures
    for (idx, item) in program.items.iter().enumerate() {
        if let Item::Function(f) = item {
            if functions.contains_key(&f.name) {
                if should_report(idx) {
                    errors.push(Diagnostic::error(
                        "E0201",
                        format!("duplicate function definition `{}`", f.name),
                        f.span,
                    ));
                }
                continue;
            }
            let mut params = Vec::new();
            for p in &f.params {
                match resolve_type(&p.ty, &structs) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                    }
                }
            }
            let return_type = match &f.return_type {
                Some(rt) => match resolve_type(rt, &structs) {
                    Ok(ty) => ty,
                    Err(e) => {
                        if should_report(idx) {
                            errors.push(e);
                        }
                        Type::Unit
                    }
                },
                None => Type::Unit,
            };
            functions.insert(
                f.name.clone(),
                FnSig {
                    name: f.name.clone(),
                    params,
                    return_type,
                    span: f.span,
                },
            );
        }
    }

    if stop_after_pass1_errors && !errors.is_empty() {
        return (
            TypedProgram {
                structs,
                functions,
                expr_types: HashMap::new(),
            },
            errors,
        );
    }

    // Pass 2: check function bodies (parallelized across threads for large programs)
    let fns: Vec<&FnDef> = program
        .items
        .iter()
        .enumerate()
        .filter_map(|(idx, it)| match it {
            Item::Function(f) if should_report(idx) => Some(f),
            _ => None,
        })
        .collect();

    let mut expr_types = HashMap::new();

    if fns.len() >= 32 {
        let num_threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .min(fns.len());
        let chunk_size = (fns.len() + num_threads - 1) / num_threads;
        let results: Vec<(HashMap<usize, Type>, Vec<Diagnostic>)> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in fns.chunks(chunk_size) {
                let structs_ref = &structs;
                let funcs_ref = &functions;
                handles.push(scope.spawn(move || {
                    let mut local_types = HashMap::new();
                    let mut local_errs = Vec::new();
                    for f in chunk {
                        let mut checker = FnChecker::new(structs_ref, funcs_ref, &f.name);
                        checker.check_fn(f);
                        local_types.extend(checker.expr_types);
                        local_errs.extend(checker.errors);
                    }
                    (local_types, local_errs)
                }));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for (lt, le) in results {
            expr_types.extend(lt);
            errors.extend(le);
        }
    } else {
        for f in fns {
            let mut checker = FnChecker::new(&structs, &functions, &f.name);
            checker.check_fn(f);
            expr_types.extend(checker.expr_types);
            errors.extend(checker.errors);
        }
    }

    (
        TypedProgram {
            structs,
            functions,
            expr_types,
        },
        errors,
    )
}

fn resolve_named_type(
    name: &str,
    structs: &HashMap<String, StructInfo>,
    span: Span,
) -> Result<Type, Diagnostic> {
    match name {
        "i64" => Ok(Type::I64),
        "i32" => Ok(Type::I32),
        "u64" => Ok(Type::U64),
        "f64" => Ok(Type::F64),
        "bool" => Ok(Type::Bool),
        other if structs.contains_key(other) => Ok(Type::Struct(other.to_string())),
        other => Err(Diagnostic::error(
            "E0202",
            format!("unknown type `{}`", other),
            span,
        )),
    }
}

/// Returns `true` if `ty` contains a reference (`&T` / `&mut T`) or a self-referential
/// cycle back to `root_struct` (directly or via `Box<T>` / nested structs), which is
/// prohibited in `@layout(SoA)` types.
fn type_violates_soa(
    root_struct: &str,
    ty: &Type,
    structs: &HashMap<String, StructInfo>,
    visited: &mut std::collections::HashSet<String>,
) -> bool {
    match ty {
        Type::Ref { .. } => true,
        Type::Box(inner) => type_violates_soa(root_struct, inner, structs, visited),
        Type::Array { elem, .. } => type_violates_soa(root_struct, elem, structs, visited),
        Type::Struct(name) => {
            if name == root_struct {
                return true;
            }
            if !visited.insert(name.clone()) {
                return false;
            }
            if let Some(info) = structs.get(name) {
                for (_, fty) in &info.fields {
                    if type_violates_soa(root_struct, fty, structs, visited) {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn resolve_type(ty: &TypeExpr, structs: &HashMap<String, StructInfo>) -> Result<Type, Diagnostic> {
    match &ty.kind {
        TypeExprKind::Unit => Ok(Type::Unit),
        TypeExprKind::Named(name) => resolve_named_type(name, structs, ty.span),
        TypeExprKind::Ref { mutable, inner } => Ok(Type::Ref {
            mutable: *mutable,
            inner: Box::new(resolve_type(inner, structs)?),
        }),
        TypeExprKind::Box(inner) => Ok(Type::Box(Box::new(resolve_type(inner, structs)?))),
        TypeExprKind::Array { elem, len } => Ok(Type::Array {
            elem: Box::new(resolve_type(elem, structs)?),
            len: *len,
        }),
    }
}

struct FnChecker<'a> {
    structs: &'a HashMap<String, StructInfo>,
    functions: &'a HashMap<String, FnSig>,
    expected_return: Type,
    scopes: Vec<HashMap<String, Type>>,
    expr_types: HashMap<usize, Type>,
    errors: Vec<Diagnostic>,
    loop_depth: usize,
}

impl<'a> FnChecker<'a> {
    fn new(
        structs: &'a HashMap<String, StructInfo>,
        functions: &'a HashMap<String, FnSig>,
        fn_name: &str,
    ) -> Self {
        let expected_return = functions
            .get(fn_name)
            .map(|s| s.return_type.clone())
            .unwrap_or(Type::Unit);
        Self {
            structs,
            functions,
            expected_return,
            scopes: vec![HashMap::new()],
            expr_types: HashMap::new(),
            errors: Vec::new(),
            loop_depth: 0,
        }
    }

    fn lookup(&self, name: &str) -> Option<Type> {
        for scope in self.scopes.iter().rev() {
            if let Some(ty) = scope.get(name) {
                return Some(ty.clone());
            }
        }
        None
    }

    fn insert(&mut self, name: String, ty: Type) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, ty);
        }
    }

    fn check_fn(&mut self, f: &FnDef) {
        if let Some(sig) = self.functions.get(&f.name) {
            for (name, _, ty) in &sig.params {
                self.insert(name.clone(), ty.clone());
            }
        }
        let body_ty = self.check_block(&f.body, Some(&self.expected_return.clone()));
        if self.expected_return != Type::Unit {
            if let Some(tail) = &f.body.tail_expr {
                if body_ty != self.expected_return {
                    self.errors.push(Diagnostic::error(
                        "E0203",
                        format!(
                            "mismatched return type: expected `{}`, found `{}`",
                            self.expected_return, body_ty
                        ),
                        tail.span,
                    ));
                }
            } else if !block_always_returns(&f.body) {
                self.errors.push(Diagnostic::error(
                    "E0204",
                    format!(
                        "function `{}` may exit without returning `{}`",
                        f.name, self.expected_return
                    ),
                    f.span,
                ));
            }
        }
    }

    fn check_block(&mut self, block: &Block, expected_tail: Option<&Type>) -> Type {
        self.scopes.push(HashMap::new());
        for stmt in &block.stmts {
            self.check_stmt(stmt);
        }
        let ty = if let Some(tail) = &block.tail_expr {
            self.check_expr(tail, expected_tail)
        } else {
            Type::Unit
        };
        self.scopes.pop();
        ty
    }

    fn check_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { name, ty, init, .. } => {
                let annotated = ty.as_ref().and_then(|t| match resolve_type(t, self.structs) {
                    Ok(rt) => Some(rt),
                    Err(e) => {
                        self.errors.push(e);
                        None
                    }
                });
                let init_ty = self.check_expr(init, annotated.as_ref());
                let final_ty = if let Some(ann) = annotated {
                    if ann != init_ty {
                        self.errors.push(Diagnostic::error(
                            "E0205",
                            format!(
                                "type mismatch in `let {}`: expected `{}`, found `{}`",
                                name, ann, init_ty
                            ),
                            init.span,
                        ));
                    }
                    ann
                } else {
                    init_ty
                };
                self.insert(name.clone(), final_ty);
            }
            StmtKind::Assign { target, value } => {
                let target_ty = self.check_expr(target, None);
                let val_ty = self.check_expr(value, Some(&target_ty));
                if target_ty != val_ty {
                    self.errors.push(Diagnostic::error(
                        "E0206",
                        format!(
                            "type mismatch in assignment: cannot assign `{}` to `{}`",
                            val_ty, target_ty
                        ),
                        value.span,
                    ));
                }
            }
            StmtKind::Expr(e) => {
                self.check_expr(e, None);
            }
            StmtKind::If {
                cond,
                then_block,
                else_block,
            } => {
                let cond_ty = self.check_expr(cond, Some(&Type::Bool));
                if cond_ty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0207",
                        format!("`if` condition must be `bool`, found `{}`", cond_ty),
                        cond.span,
                    ));
                }
                self.check_block(then_block, None);
                if let Some(eb) = else_block {
                    self.check_block(eb, None);
                }
            }
            StmtKind::While { cond, body } => {
                let cond_ty = self.check_expr(cond, Some(&Type::Bool));
                if cond_ty != Type::Bool {
                    self.errors.push(Diagnostic::error(
                        "E0208",
                        format!("`while` condition must be `bool`, found `{}`", cond_ty),
                        cond.span,
                    ));
                }
                self.loop_depth += 1;
                self.check_block(body, None);
                self.loop_depth -= 1;
            }
            StmtKind::Return(opt_expr) => {
                let expected = self.expected_return.clone();
                let actual = match opt_expr {
                    Some(e) => self.check_expr(e, Some(&expected)),
                    None => Type::Unit,
                };
                if actual != expected {
                    self.errors.push(Diagnostic::error(
                        "E0203",
                        format!(
                            "mismatched return type: expected `{}`, found `{}`",
                            expected, actual
                        ),
                        stmt.span,
                    ));
                }
            }
            StmtKind::Break => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::error(
                        "E0209",
                        "`break` outside of a loop",
                        stmt.span,
                    ));
                }
            }
            StmtKind::Continue => {
                if self.loop_depth == 0 {
                    self.errors.push(Diagnostic::error(
                        "E0210",
                        "`continue` outside of a loop",
                        stmt.span,
                    ));
                }
            }
        }
    }

    fn check_expr(&mut self, expr: &Expr, expected: Option<&Type>) -> Type {
        let ty = match &expr.kind {
            ExprKind::IntLit(_) => match expected {
                Some(Type::I32) => Type::I32,
                Some(Type::U64) => Type::U64,
                _ => Type::I64,
            },
            ExprKind::FloatLit(_) => Type::F64,
            ExprKind::BoolLit(_) => Type::Bool,
            ExprKind::UnitLit => Type::Unit,
            ExprKind::Ident(name) => match self.lookup(name) {
                Some(t) => t,
                None => {
                    self.errors.push(Diagnostic::error(
                        "E0211",
                        format!("undefined variable `{}`", name),
                        expr.span,
                    ));
                    Type::I64
                }
            },
            ExprKind::Unary { op, expr: inner } => {
                let inner_ty = self.check_expr(inner, expected);
                match op {
                    UnaryOp::Neg => {
                        if !matches!(inner_ty, Type::I64 | Type::I32 | Type::F64) {
                            self.errors.push(Diagnostic::error(
                                "E0212",
                                format!("cannot apply unary `-` to type `{}`", inner_ty),
                                expr.span,
                            ));
                        }
                        inner_ty
                    }
                    UnaryOp::Not => {
                        if inner_ty != Type::Bool {
                            self.errors.push(Diagnostic::error(
                                "E0212",
                                format!("cannot apply `!` to type `{}`", inner_ty),
                                expr.span,
                            ));
                        }
                        Type::Bool
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let lhs_ty = self.check_expr(lhs, None);
                let rhs_ty = self.check_expr(rhs, Some(&lhs_ty));
                if lhs_ty != rhs_ty {
                    self.errors.push(Diagnostic::error(
                        "E0213",
                        format!(
                            "mismatched operand types for `{:?}`: `{}` and `{}`",
                            op, lhs_ty, rhs_ty
                        ),
                        expr.span,
                    ));
                }
                match op {
                    BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                        if !lhs_ty.is_numeric() {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("arithmetic operator requires numeric type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        lhs_ty
                    }
                    BinaryOp::BitAnd
                    | BinaryOp::BitOr
                    | BinaryOp::BitXor
                    | BinaryOp::Shl
                    | BinaryOp::Shr => {
                        if !lhs_ty.is_integer() {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("bitwise operator requires integer type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        lhs_ty
                    }
                    BinaryOp::Eq | BinaryOp::Ne => Type::Bool,
                    BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                        if !lhs_ty.is_numeric() {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("comparison requires numeric type, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        Type::Bool
                    }
                    BinaryOp::And | BinaryOp::Or => {
                        if lhs_ty != Type::Bool {
                            self.errors.push(Diagnostic::error(
                                "E0214",
                                format!("logical operator requires `bool`, found `{}`", lhs_ty),
                                expr.span,
                            ));
                        }
                        Type::Bool
                    }
                }
            }
            ExprKind::Borrow { mutable, expr: inner } => {
                let inner_ty = self.check_expr(inner, None);
                Type::Ref {
                    mutable: *mutable,
                    inner: Box::new(inner_ty),
                }
            }
            ExprKind::Deref(inner) => {
                let inner_ty = self.check_expr(inner, None);
                match inner_ty {
                    Type::Ref { inner, .. } => *inner,
                    Type::Box(inner) => *inner,
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0215",
                            format!("cannot dereference type `{}`", other),
                            expr.span,
                        ));
                        other
                    }
                }
            }
            ExprKind::Call { callee, args } => self.check_call(callee, args, expr.span),
            ExprKind::StructLit { name, fields } => {
                let Some(info) = self.structs.get(name) else {
                    self.errors.push(Diagnostic::error(
                        "E0216",
                        format!("unknown struct `{}`", name),
                        expr.span,
                    ));
                    return Type::Struct(name.clone());
                };
                if fields.len() != info.fields.len() {
                    self.errors.push(Diagnostic::error(
                        "E0217",
                        format!(
                            "struct `{}` expects {} fields, found {}",
                            name,
                            info.fields.len(),
                            fields.len()
                        ),
                        expr.span,
                    ));
                }
                for (fname, fexpr) in fields {
                    if let Some((_, expected_ty)) = info.fields.iter().find(|(n, _)| n == fname) {
                        let actual = self.check_expr(fexpr, Some(expected_ty));
                        if &actual != expected_ty {
                            self.errors.push(Diagnostic::error(
                                "E0218",
                                format!(
                                    "field `{}` of `{}` expects `{}`, found `{}`",
                                    fname, name, expected_ty, actual
                                ),
                                fexpr.span,
                            ));
                        }
                    } else {
                        self.errors.push(Diagnostic::error(
                            "E0219",
                            format!("struct `{}` has no field `{}`", name, fname),
                            fexpr.span,
                        ));
                    }
                }
                Type::Struct(name.clone())
            }
            ExprKind::FieldAccess { base, field } => {
                let base_ty = self.check_expr(base, None);
                let struct_name = match &base_ty {
                    Type::Struct(n) => Some(n.as_str()),
                    Type::Ref { inner, .. } => match inner.as_ref() {
                        Type::Struct(n) => Some(n.as_str()),
                        _ => None,
                    },
                    Type::Box(inner) => match inner.as_ref() {
                        Type::Struct(n) => Some(n.as_str()),
                        _ => None,
                    },
                    _ => None,
                };
                if let Some(sname) = struct_name {
                    if let Some(info) = self.structs.get(sname) {
                        if let Some((_, fty)) = info.fields.iter().find(|(n, _)| n == field) {
                            fty.clone()
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0219",
                                format!("struct `{}` has no field `{}`", sname, field),
                                expr.span,
                            ));
                            Type::I64
                        }
                    } else {
                        Type::I64
                    }
                } else {
                    self.errors.push(Diagnostic::error(
                        "E0220",
                        format!("cannot access field `{}` on type `{}`", field, base_ty),
                        expr.span,
                    ));
                    Type::I64
                }
            }
            ExprKind::ArrayLit(elems) => {
                let expected_elem = match expected {
                    Some(Type::Array { elem, .. }) => Some(elem.as_ref()),
                    _ => None,
                };
                if elems.is_empty() {
                    let elem_ty = expected_elem.cloned().unwrap_or(Type::I64);
                    Type::Array {
                        elem: Box::new(elem_ty),
                        len: 0,
                    }
                } else {
                    let first_ty = self.check_expr(&elems[0], expected_elem);
                    for e in &elems[1..] {
                        let t = self.check_expr(e, Some(&first_ty));
                        if t != first_ty {
                            self.errors.push(Diagnostic::error(
                                "E0221",
                                format!(
                                    "array element type mismatch: expected `{}`, found `{}`",
                                    first_ty, t
                                ),
                                e.span,
                            ));
                        }
                    }
                    Type::Array {
                        elem: Box::new(first_ty),
                        len: elems.len(),
                    }
                }
            }
            ExprKind::ArrayRepeat { value, len } => {
                let expected_elem = match expected {
                    Some(Type::Array { elem, .. }) => Some(elem.as_ref()),
                    _ => None,
                };
                let elem_ty = self.check_expr(value, expected_elem);
                Type::Array {
                    elem: Box::new(elem_ty),
                    len: *len,
                }
            }
            ExprKind::Index { base, index } => {
                let base_ty = self.check_expr(base, None);
                let idx_ty = self.check_expr(index, Some(&Type::I64));
                if !idx_ty.is_integer() {
                    self.errors.push(Diagnostic::error(
                        "E0222",
                        format!("array index must be an integer, found `{}`", idx_ty),
                        index.span,
                    ));
                }
                match base_ty {
                    Type::Array { elem, .. } => *elem,
                    Type::Ref { inner, .. } => match *inner {
                        Type::Array { elem, .. } => *elem,
                        other => {
                            self.errors.push(Diagnostic::error(
                                "E0223",
                                format!("cannot index into type `{}`", other),
                                expr.span,
                            ));
                            Type::I64
                        }
                    },
                    other => {
                        self.errors.push(Diagnostic::error(
                            "E0223",
                            format!("cannot index into type `{}`", other),
                            expr.span,
                        ));
                        Type::I64
                    }
                }
            }
            ExprKind::Cast { expr: inner, ty } => {
                let from_ty = self.check_expr(inner, None);
                match resolve_type(ty, self.structs) {
                    Ok(to_ty) => {
                        if !(from_ty.is_numeric() || from_ty == Type::Bool)
                            || !to_ty.is_numeric()
                        {
                            self.errors.push(Diagnostic::error(
                                "E0224",
                                format!("invalid cast from `{}` to `{}`", from_ty, to_ty),
                                expr.span,
                            ));
                        }
                        to_ty
                    }
                    Err(e) => {
                        self.errors.push(e);
                        from_ty
                    }
                }
            }
        };
        self.expr_types.insert(expr.id, ty.clone());
        ty
    }

    fn check_call(&mut self, callee: &str, args: &[Expr], span: Span) -> Type {
        // Built-in intrinsics
        match callee {
            "print_i64" | "println_i64" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                } else {
                    let t = self.check_expr(&args[0], Some(&Type::I64));
                    if t != Type::I64 {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `i64`, found `{}`", callee, t),
                            args[0].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "print_f64" | "println_f64" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                } else {
                    let t = self.check_expr(&args[0], Some(&Type::F64));
                    if t != Type::F64 {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `f64`, found `{}`", callee, t),
                            args[0].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "print_bool" | "println_bool" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 argument, found {}", callee, args.len()),
                        span,
                    ));
                } else {
                    let t = self.check_expr(&args[0], Some(&Type::Bool));
                    if t != Type::Bool {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects `bool`, found `{}`", callee, t),
                            args[0].span,
                        ));
                    }
                }
                return Type::Unit;
            }
            "box_new" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`box_new` expects 1 argument, found {}", args.len()),
                        span,
                    ));
                    return Type::Box(Box::new(Type::I64));
                }
                let inner = self.check_expr(&args[0], None);
                return Type::Box(Box::new(inner));
            }
            "size_of" | "align_of" => {
                if args.len() != 1 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!("`{}` expects 1 type argument, found {}", callee, args.len()),
                        span,
                    ));
                    return Type::I64;
                }
                match &args[0].kind {
                    ExprKind::Ident(type_name) => {
                        if resolve_named_type(type_name, self.structs, args[0].span).is_err() {
                            self.errors.push(Diagnostic::error(
                                "E0203",
                                format!("unknown type `{}` in `{}`", type_name, callee),
                                args[0].span,
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            format!("`{}` expects a type name", callee),
                            args[0].span,
                        ));
                    }
                }
                return Type::I64;
            }
            "offset_of" => {
                if args.len() != 2 {
                    self.errors.push(Diagnostic::error(
                        "E0225",
                        format!(
                            "`offset_of` expects 2 arguments (StructType, field), found {}",
                            args.len()
                        ),
                        span,
                    ));
                    return Type::I64;
                }
                match (&args[0].kind, &args[1].kind) {
                    (ExprKind::Ident(struct_name), ExprKind::Ident(field_name)) => {
                        if let Some(sinfo) = self.structs.get(struct_name) {
                            if !sinfo.fields.iter().any(|(f, _)| f == field_name) {
                                self.errors.push(Diagnostic::error(
                                    "E0215",
                                    format!(
                                        "struct `{}` has no field `{}` in `offset_of`",
                                        struct_name, field_name
                                    ),
                                    args[1].span,
                                ));
                            }
                        } else {
                            self.errors.push(Diagnostic::error(
                                "E0203",
                                format!("unknown struct `{}` in `offset_of`", struct_name),
                                args[0].span,
                            ));
                        }
                    }
                    _ => {
                        self.errors.push(Diagnostic::error(
                            "E0226",
                            "`offset_of` expects `(StructName, field_name)` identifiers",
                            span,
                        ));
                    }
                }
                return Type::I64;
            }
            "mem_alloc" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::U64;
            }
            "mem_realloc" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64],
                    span,
                );
                return Type::U64;
            }
            "mem_dealloc" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "mem_read_i64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "mem_write_i64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "mem_read_u64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::U64;
            }
            "mem_write_u64" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::U64], span);
                return Type::Unit;
            }
            "mem_read_u8" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "mem_write_u8" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64, Type::I64], span);
                return Type::Unit;
            }
            "mem_copy_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64, Type::I64], span);
                return Type::Unit;
            }
            "mem_zero_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::Unit;
            }
            // Isolated OS / io_uring / epoll / kqueue / mmap / splice intrinsics
            // (used exclusively by std/sys/ modules)
            "sys_platform_id" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_uring_disabled_by_env" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sys_open_bytes" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::I64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_open_temp" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_unlink_bytes" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_close" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_file_size" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_ftruncate" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::I64;
            }
            "sys_pread" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_pwrite" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_read" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_write" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_readv" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_writev" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_pipe_create" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_socketpair_create" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::Bool], span);
                return Type::I64;
            }
            "sys_splice" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_mmap_ro" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64, Type::I64], span);
                return Type::U64;
            }
            "sys_munmap" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_last_errno" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_monotonic_ns" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_uring_probe" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::Bool;
            }
            "sys_uring_create" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::U64;
            }
            "sys_uring_destroy" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_register_buffers" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::U64, Type::U64, Type::U64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_unregister_buffers" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_prep_nop" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "sys_uring_prep_read" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_write" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_readv" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_writev" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_read_fixed" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_prep_write_fixed" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[
                        Type::U64,
                        Type::I64,
                        Type::U64,
                        Type::I64,
                        Type::I64,
                        Type::I64,
                        Type::U64,
                    ],
                    span,
                );
                return Type::I64;
            }
            "sys_uring_submit" => {
                self.check_builtin_args(callee, args, &[Type::U64], span);
                return Type::I64;
            }
            "sys_uring_submit_and_wait" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::I64], span);
                return Type::I64;
            }
            "sys_uring_wait_cqe" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "sys_uring_peek_cqe" => {
                self.check_builtin_args(callee, args, &[Type::U64, Type::U64], span);
                return Type::I64;
            }
            "sys_poll_create" => {
                self.check_builtin_args(callee, args, &[], span);
                return Type::I64;
            }
            "sys_poll_close" => {
                self.check_builtin_args(callee, args, &[Type::I64], span);
                return Type::I64;
            }
            "sys_poll_add" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_poll_mod" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::I64, Type::I64, Type::U64],
                    span,
                );
                return Type::I64;
            }
            "sys_poll_del" => {
                self.check_builtin_args(callee, args, &[Type::I64, Type::I64], span);
                return Type::I64;
            }
            "sys_poll_wait" => {
                self.check_builtin_args(
                    callee,
                    args,
                    &[Type::I64, Type::U64, Type::I64, Type::I64],
                    span,
                );
                return Type::I64;
            }
            _ => {}
        }

        let Some(sig) = self.functions.get(callee) else {
            self.errors.push(Diagnostic::error(
                "E0227",
                format!("undefined function `{}`", callee),
                span,
            ));
            for a in args {
                self.check_expr(a, None);
            }
            return Type::Unit;
        };

        if args.len() != sig.params.len() {
            self.errors.push(Diagnostic::error(
                "E0225",
                format!(
                    "function `{}` expects {} arguments, found {}",
                    callee,
                    sig.params.len(),
                    args.len()
                ),
                span,
            ));
        }

        for (arg, (_, _, expected_ty)) in args.iter().zip(sig.params.iter()) {
            let actual = self.check_expr(arg, Some(expected_ty));
            if &actual != expected_ty {
                self.errors.push(Diagnostic::error(
                    "E0226",
                    format!(
                        "argument type mismatch in call to `{}`: expected `{}`, found `{}`",
                        callee, expected_ty, actual
                    ),
                    arg.span,
                ));
            }
        }

        sig.return_type.clone()
    }

    fn check_builtin_args(
        &mut self,
        callee: &str,
        args: &[Expr],
        expected: &[Type],
        span: Span,
    ) {
        if args.len() != expected.len() {
            self.errors.push(Diagnostic::error(
                "E0225",
                format!(
                    "`{}` expects {} argument(s), found {}",
                    callee,
                    expected.len(),
                    args.len()
                ),
                span,
            ));
            for a in args {
                self.check_expr(a, None);
            }
            return;
        }
        for (arg, exp) in args.iter().zip(expected.iter()) {
            let actual = self.check_expr(arg, Some(exp));
            if &actual != exp {
                self.errors.push(Diagnostic::error(
                    "E0226",
                    format!(
                        "`{}` expects `{}`, found `{}`",
                        callee, exp, actual
                    ),
                    arg.span,
                ));
            }
        }
    }
}

fn block_always_returns(block: &Block) -> bool {
    if block.tail_expr.is_some() {
        return true;
    }
    for stmt in &block.stmts {
        match &stmt.kind {
            StmtKind::Return(_) => return true,
            StmtKind::If {
                then_block,
                else_block: Some(eb),
                ..
            } => {
                if block_always_returns(then_block) && block_always_returns(eb) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}
