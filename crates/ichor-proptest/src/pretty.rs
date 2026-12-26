//! Deterministic `.ichor` AST pretty-printer and structural equality comparator.
//!
//! Used by lexer/parser round-trip property tests to guarantee that pretty-printing
//! any valid AST and re-parsing it preserves the exact syntactic structure.

use ichor_ast::*;

/// Formats an `f64` literal so `ichor_lexer::lex` always lexes it as `TokenKind::FloatLit`.
pub fn format_float_literal(v: f64) -> String {
    let s = format!("{}", v);
    if s.contains('.') {
        s
    } else {
        format!("{}.0", s)
    }
}

/// Pretty-prints a full `.ichor` [`Program`] into valid, unambiguously parseable source text.
pub fn pretty_print_program(program: &Program) -> String {
    let mut out = String::new();
    for (idx, item) in program.items.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n\n");
        }
        match item {
            Item::Struct(s) => write_struct(s, &mut out),
            Item::TraitImpl(ti) => {
                if ti.is_unsafe {
                    out.push_str("unsafe ");
                }
                out.push_str("impl ");
                if ti.is_negative {
                    out.push('!');
                }
                out.push_str(&format!("{} for {} {{}}", ti.trait_kind, ti.target_type));
            }
            Item::Function(f) => write_fn(f, &mut out),
            Item::ExternFn(ef) => {
                out.push_str(&format!("extern \"{}\" fn {}(", ef.abi, ef.name));
                for (i, p) in ef.params.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    if p.mutable {
                        out.push_str("mut ");
                    }
                    out.push_str(&p.name);
                    out.push_str(": ");
                    write_type(&p.ty, &mut out);
                }
                out.push(')');
                if let Some(ret) = &ef.return_type {
                    out.push_str(" -> ");
                    write_type(ret, &mut out);
                }
                out.push(';');
            }
            Item::Static(st) => {
                out.push_str("static ");
                if st.mutable {
                    out.push_str("mut ");
                }
                out.push_str(&st.name);
                out.push_str(": ");
                write_type(&st.ty, &mut out);
                out.push_str(" = ");
                write_expr(&st.init, &mut out);
                out.push(';');
            }
            Item::Import(imp) => {
                for attr in &imp.attrs {
                    out.push_str("#[");
                    out.push_str(&attr.name);
                    if !attr.args.is_empty() {
                        out.push('(');
                        out.push_str(&attr.args.join(", "));
                        out.push(')');
                    }
                    out.push_str("]\n");
                }
                out.push_str("import ");
                out.push_str(&imp.path.join("::"));
                out.push(';');
            }
            Item::Const(_)
            | Item::Mod(_)
            | Item::TypeAlias(_)
            | Item::Enum(_)
            | Item::Trait(_)
            | Item::Impl(_)
            | Item::Effect(_) => {}
        }
    }
    out.push('\n');
    out
}

fn write_struct(s: &StructDef, out: &mut String) {
    match s.attrs.repr {
        ReprKind::Ichor => {}
        ReprKind::C => out.push_str("@repr(C)\n"),
        ReprKind::Packed => out.push_str("@repr(packed)\n"),
    }
    if let Some(align) = s.attrs.align {
        out.push_str(&format!("@align({})\n", align));
    }
    if s.attrs.layout_soa {
        out.push_str("@layout(SoA)\n");
    }
    out.push_str("struct ");
    out.push_str(&s.name);
    out.push_str(" {\n");
    for field in &s.fields {
        out.push_str("    ");
        out.push_str(&field.name);
        out.push_str(": ");
        write_type(&field.ty, out);
        out.push_str(",\n");
    }
    out.push('}');
}

fn write_fn(f: &FnDef, out: &mut String) {
    for attr in &f.attrs {
        out.push_str("#[");
        out.push_str(&attr.name);
        if !attr.args.is_empty() {
            out.push('(');
            out.push_str(&attr.args.join(", "));
            out.push(')');
        }
        out.push_str("]\n");
    }
    if f.is_unsafe {
        out.push_str("unsafe ");
    }
    if f.is_async {
        out.push_str("async ");
    }
    out.push_str("fn ");
    out.push_str(&f.name);
    out.push('(');
    for (i, p) in f.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if p.mutable {
            out.push_str("mut ");
        }
        out.push_str(&p.name);
        out.push_str(": ");
        write_type(&p.ty, out);
    }
    out.push(')');
    if let Some(ret) = &f.return_type {
        out.push_str(" -> ");
        write_type(ret, out);
    }
    out.push(' ');
    write_block(&f.body, 0, out);
}

pub fn write_type(ty: &TypeExpr, out: &mut String) {
    match &ty.kind {
        TypeExprKind::Named(name) => out.push_str(name),
        TypeExprKind::Unit => out.push_str("()"),
        TypeExprKind::Ref { mutable, inner } => {
            if *mutable {
                out.push_str("&mut ");
            } else if matches!(inner.kind, TypeExprKind::Ref { .. }) {
                // Separate adjacent `&` tokens so the lexer does not fuse them into `&&`.
                out.push_str("& ");
            } else {
                out.push('&');
            }
            write_type(inner, out);
        }
        TypeExprKind::RawPtr { mutable, inner } => {
            if *mutable {
                out.push_str("*mut ");
            } else {
                out.push_str("*const ");
            }
            write_type(inner, out);
        }
        TypeExprKind::Box(inner) => {
            out.push_str("Box<");
            write_type(inner, out);
            if matches!(inner.kind, TypeExprKind::Box(_)) {
                // Separate adjacent `>` tokens so the lexer does not fuse them into `>>`.
                out.push(' ');
            }
            out.push('>');
        }
        TypeExprKind::Array { elem, len } => {
            out.push('[');
            write_type(elem, out);
            out.push_str("; ");
            out.push_str(&len.to_string());
            out.push(']');
        }
        TypeExprKind::Simd { elem, lanes } => {
            out.push_str("Simd<");
            write_type(elem, out);
            out.push_str(", ");
            out.push_str(&lanes.to_string());
            out.push('>');
        }
        TypeExprKind::Error => out.push_str("/*error*/"),
        TypeExprKind::Path(segs) => out.push_str(&segs.join("::")),
        TypeExprKind::Generic { name, .. } => out.push_str(name),
        TypeExprKind::Tuple(_) => out.push_str("()"),
        TypeExprKind::Slice(inner) => {
            out.push('[');
            write_type(inner, out);
            out.push(']');
        }
        TypeExprKind::FnPtr { .. } => out.push_str("fn()"),
    }
}

fn write_indent(indent: usize, out: &mut String) {
    for _ in 0..indent {
        out.push_str("    ");
    }
}

fn write_block(block: &Block, indent: usize, out: &mut String) {
    out.push_str("{\n");
    for stmt in &block.stmts {
        write_indent(indent + 1, out);
        write_stmt(stmt, indent + 1, out);
        out.push('\n');
    }
    if let Some(tail) = &block.tail_expr {
        write_indent(indent + 1, out);
        write_expr(tail, out);
        out.push('\n');
    }
    write_indent(indent, out);
    out.push('}');
}

fn write_stmt(stmt: &Stmt, indent: usize, out: &mut String) {
    match &stmt.kind {
        StmtKind::Let {
            name,
            mutable,
            ty,
            init,
        } => {
            out.push_str("let ");
            if *mutable {
                out.push_str("mut ");
            }
            out.push_str(name);
            if let Some(t) = ty {
                out.push_str(": ");
                write_type(t, out);
            }
            out.push_str(" = ");
            write_expr(init, out);
            out.push(';');
        }
        StmtKind::Assign { target, value } => {
            write_expr(target, out);
            out.push_str(" = ");
            write_expr(value, out);
            out.push(';');
        }
        StmtKind::Expr(e) => {
            write_expr(e, out);
            out.push(';');
        }
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            out.push_str("if ");
            write_cond_expr(cond, out);
            out.push(' ');
            write_block(then_block, indent, out);
            if let Some(eb) = else_block {
                out.push_str(" else ");
                write_block(eb, indent, out);
            }
        }
        StmtKind::While { cond, body } => {
            out.push_str("while ");
            write_cond_expr(cond, out);
            out.push(' ');
            write_block(body, indent, out);
        }
        StmtKind::Scope { body } => {
            out.push_str("scope ");
            write_block(body, indent, out);
        }
        StmtKind::Return(val) => {
            out.push_str("return");
            if let Some(v) = val {
                out.push(' ');
                write_expr(v, out);
            }
            out.push(';');
        }
        StmtKind::Break => out.push_str("break;"),
        StmtKind::Continue => out.push_str("continue;"),
        StmtKind::BreakVal(opt) => {
            out.push_str("break");
            if let Some(e) = opt {
                out.push(' ');
                write_expr(e, out);
            }
            out.push(';');
        }
        StmtKind::LetPat { init, .. } => {
            out.push_str("let _ = ");
            write_expr(init, out);
            out.push(';');
        }
        StmtKind::For { iter, body, .. } => {
            out.push_str("for _ in ");
            write_expr(iter, out);
            out.push(' ');
            write_block(body, indent, out);
        }
        StmtKind::Loop { body, .. } => {
            out.push_str("loop ");
            write_block(body, indent, out);
        }
        StmtKind::Error => out.push_str("/*error*/;"),
    }
}

/// Parenthesizes `StructLit` in `if`/`while` conditions so `{` is never mistaken for the block start.
fn write_cond_expr(expr: &Expr, out: &mut String) {
    if matches!(expr.kind, ExprKind::StructLit { .. }) {
        out.push('(');
        write_expr(expr, out);
        out.push(')');
    } else {
        write_expr(expr, out);
    }
}

/// Pretty-prints an [`Expr`] with explicit parentheses around compound expressions
/// so precedence and associativity round-trip identically.
pub fn write_expr(expr: &Expr, out: &mut String) {
    match &expr.kind {
        ExprKind::IntLit(v) => {
            if *v < 0 {
                out.push_str(&format!("(-{})", v.unsigned_abs()));
            } else {
                out.push_str(&v.to_string());
            }
        }
        ExprKind::FloatLit(v) => {
            if *v < 0.0 {
                out.push_str(&format!("(-{})", format_float_literal(-v)));
            } else {
                out.push_str(&format_float_literal(*v));
            }
        }
        ExprKind::BoolLit(b) => out.push_str(if *b { "true" } else { "false" }),
        ExprKind::StringLit(s) => {
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '\\' => out.push_str("\\\\"),
                    '"' => out.push_str("\\\""),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    '\0' => out.push_str("\\0"),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        ExprKind::UnitLit => out.push_str("()"),
        ExprKind::Error => out.push_str("/*error*/"),
        ExprKind::Ident(s) => out.push_str(s),
        ExprKind::Unary { op, expr } => {
            out.push('(');
            match op {
                UnaryOp::Neg => out.push('-'),
                UnaryOp::Not => out.push('!'),
                UnaryOp::BitNot => out.push('~'),
            }
            write_expr_atom(expr, out);
            out.push(')');
        }
        ExprKind::Binary { op, lhs, rhs } => {
            out.push('(');
            write_expr(lhs, out);
            out.push(' ');
            out.push_str(binary_op_str(*op));
            out.push(' ');
            write_expr(rhs, out);
            out.push(')');
        }
        ExprKind::Borrow { mutable, expr } => {
            out.push('(');
            if *mutable {
                out.push_str("&mut ");
            } else {
                out.push('&');
            }
            write_expr_atom(expr, out);
            out.push(')');
        }
        ExprKind::Deref(inner) => {
            out.push_str("(*");
            write_expr_atom(inner, out);
            out.push(')');
        }
        ExprKind::Call {
            callee,
            args,
            ..
        } => {
            out.push_str(callee);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(a, out);
            }
            out.push(')');
        }
        ExprKind::SimdAssociatedCall { ty, method, args } => {
            write_type(ty, out);
            out.push_str("::");
            out.push_str(method);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(a, out);
            }
            out.push(')');
        }
        ExprKind::StructLit {
            name,
            fields,
            ..
        } => {
            out.push_str(name);
            out.push_str(" { ");
            for (i, (fname, fval)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                out.push_str(fname);
                out.push_str(": ");
                write_expr(fval, out);
            }
            out.push_str(" }");
        }
        ExprKind::FieldAccess { base, field } => {
            write_expr_atom(base, out);
            out.push('.');
            out.push_str(field);
        }
        ExprKind::ArrayLit(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(item, out);
            }
            out.push(']');
        }
        ExprKind::ArrayRepeat { value, len } => {
            out.push('[');
            write_expr(value, out);
            out.push_str("; ");
            out.push_str(&len.to_string());
            out.push(']');
        }
        ExprKind::Index { base, index } => {
            write_expr_atom(base, out);
            out.push('[');
            write_expr(index, out);
            out.push(']');
        }
        ExprKind::Cast { expr, ty } => {
            out.push('(');
            write_expr(expr, out);
            out.push_str(" as ");
            write_type(ty, out);
            out.push(')');
        }
        ExprKind::UnsafeBlock(block) => {
            out.push_str("unsafe ");
            write_block(block, 0, out);
        }
        ExprKind::Await(inner) => {
            out.push_str("(await ");
            write_expr(inner, out);
            out.push(')');
        }
        ExprKind::CharLit(c) => out.push_str(&format!("'{}'", c)),
        ExprKind::StringInterp { .. } => out.push_str("\"\""),
        ExprKind::PathExpr(segs) => out.push_str(&segs.join("::")),
        ExprKind::Move(inner) => {
            out.push_str("move ");
            write_expr(inner, out);
        }
        ExprKind::MutArg(inner) => {
            out.push_str("mut ");
            write_expr(inner, out);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            write_expr(receiver, out);
            out.push('.');
            out.push_str(method);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(a, out);
            }
            out.push(')');
        }
        ExprKind::PathCall { path, args, .. } => {
            out.push_str(&path.join("::"));
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(a, out);
            }
            out.push(')');
        }
        ExprKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(e, out);
            }
            out.push(')');
        }
        ExprKind::TupleIndex { base, index } => {
            write_expr(base, out);
            out.push('.');
            out.push_str(&index.to_string());
        }
        ExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            write_expr(start, out);
            out.push_str(if *inclusive { "..=" } else { ".." });
            write_expr(end, out);
        }
        ExprKind::Closure { body, .. } => {
            out.push_str("|| ");
            write_expr(body, out);
        }
        ExprKind::Match { scrutinee, .. } => {
            out.push_str("match ");
            write_expr(scrutinee, out);
            out.push_str(" {}");
        }
        ExprKind::IfExpr {
            cond, then_block, ..
        } => {
            out.push_str("if ");
            write_expr(cond, out);
            out.push(' ');
            write_block(then_block, 0, out);
        }
        ExprKind::LoopExpr(block) => {
            out.push_str("loop ");
            write_block(block, 0, out);
        }
        ExprKind::BlockExpr(block) => write_block(block, 0, out),
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            out.push_str("try ");
            write_block(try_block, 0, out);
            out.push_str(" catch _ ");
            write_block(catch_block, 0, out);
        }
        ExprKind::Provide { body, .. } => {
            out.push_str("provide {} ");
            write_block(body, 0, out);
        }
        ExprKind::TryOp(inner) => {
            write_expr(inner, out);
            out.push('?');
        }
        ExprKind::CallExpr { callee, args } => {
            write_expr_atom(callee, out);
            out.push('(');
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_expr(a, out);
            }
            out.push(')');
        }
        ExprKind::EnumVariant {
            enum_name,
            variant,
            fields,
        } => {
            if let Some(en) = enum_name {
                out.push_str(en);
                out.push_str("::");
            }
            out.push_str(variant);
            match fields {
                EnumVariantInit::Unit => {}
                EnumVariantInit::Tuple(es) => {
                    out.push('(');
                    for (i, e) in es.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        write_expr(e, out);
                    }
                    out.push(')');
                }
                EnumVariantInit::Struct(fs) => {
                    out.push_str(" { ");
                    for (i, (fname, fval)) in fs.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(fname);
                        out.push_str(": ");
                        write_expr(fval, out);
                    }
                    out.push_str(" }");
                }
            }
        }
    }
}

fn write_expr_atom(expr: &Expr, out: &mut String) {
    match &expr.kind {
        ExprKind::IntLit(v) if *v >= 0 => out.push_str(&v.to_string()),
        ExprKind::FloatLit(v) if *v >= 0.0 => out.push_str(&format_float_literal(*v)),
        ExprKind::BoolLit(_) | ExprKind::StringLit(_) | ExprKind::UnitLit | ExprKind::Ident(_) => {
            write_expr(expr, out)
        }
        ExprKind::Call { .. }
        | ExprKind::ArrayLit(_)
        | ExprKind::ArrayRepeat { .. }
        | ExprKind::FieldAccess { .. }
        | ExprKind::Index { .. } => write_expr(expr, out),
        _ => {
            out.push('(');
            write_expr(expr, out);
            out.push(')');
        }
    }
}

fn binary_op_str(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Eq => "==",
        BinaryOp::Ne => "!=",
        BinaryOp::Lt => "<",
        BinaryOp::Le => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::Ge => ">=",
        BinaryOp::And => "&&",
        BinaryOp::Or => "||",
        BinaryOp::BitAnd => "&",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
    }
}

/// Structural AST equality ignoring byte `Span`s and parser-assigned `Expr.id`s.
pub fn ast_structurally_eq(a: &Program, b: &Program) -> bool {
    a.items.len() == b.items.len()
        && a.items
            .iter()
            .zip(&b.items)
            .all(|(x, y)| item_eq(x, y))
}

fn item_eq(a: &Item, b: &Item) -> bool {
    match (a, b) {
        (Item::Struct(x), Item::Struct(y)) => {
            x.name == y.name
                && x.attrs == y.attrs
                && x.fields.len() == y.fields.len()
                && x.fields
                    .iter()
                    .zip(&y.fields)
                    .all(|(fx, fy)| fx.name == fy.name && type_eq(&fx.ty, &fy.ty))
        }
        (Item::Function(x), Item::Function(y)) => {
            x.name == y.name
                && x.params.len() == y.params.len()
                && x.params.iter().zip(&y.params).all(|(px, py)| {
                    px.name == py.name && px.mutable == py.mutable && type_eq(&px.ty, &py.ty)
                })
                && opt_type_eq(&x.return_type, &y.return_type)
                && block_eq(&x.body, &y.body)
        }
        (Item::Import(x), Item::Import(y)) => x.path == y.path,
        (Item::TraitImpl(x), Item::TraitImpl(y)) => {
            x.is_unsafe == y.is_unsafe
                && x.is_negative == y.is_negative
                && x.trait_kind == y.trait_kind
                && x.target_type == y.target_type
        }
        _ => false,
    }
}

fn opt_type_eq(a: &Option<TypeExpr>, b: &Option<TypeExpr>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => type_eq(x, y),
        _ => false,
    }
}

fn type_eq(a: &TypeExpr, b: &TypeExpr) -> bool {
    match (&a.kind, &b.kind) {
        (TypeExprKind::Named(x), TypeExprKind::Named(y)) => x == y,
        (TypeExprKind::Unit, TypeExprKind::Unit) => true,
        (
            TypeExprKind::Ref {
                mutable: mx,
                inner: ix,
            },
            TypeExprKind::Ref {
                mutable: my,
                inner: iy,
            },
        ) => mx == my && type_eq(ix, iy),
        (TypeExprKind::Box(x), TypeExprKind::Box(y)) => type_eq(x, y),
        (
            TypeExprKind::Array { elem: ex, len: lx },
            TypeExprKind::Array { elem: ey, len: ly },
        ) => lx == ly && type_eq(ex, ey),
        (
            TypeExprKind::Simd {
                elem: ex,
                lanes: lx,
            },
            TypeExprKind::Simd {
                elem: ey,
                lanes: ly,
            },
        ) => lx == ly && type_eq(ex, ey),
        _ => false,
    }
}

fn block_eq(a: &Block, b: &Block) -> bool {
    a.stmts.len() == b.stmts.len()
        && a.stmts.iter().zip(&b.stmts).all(|(x, y)| stmt_eq(x, y))
        && match (&a.tail_expr, &b.tail_expr) {
            (None, None) => true,
            (Some(x), Some(y)) => expr_eq(x, y),
            _ => false,
        }
}

fn stmt_eq(a: &Stmt, b: &Stmt) -> bool {
    match (&a.kind, &b.kind) {
        (
            StmtKind::Let {
                name: nx,
                mutable: mx,
                ty: tx,
                init: ix,
            },
            StmtKind::Let {
                name: ny,
                mutable: my,
                ty,
                init: iy,
            },
        ) => nx == ny && mx == my && opt_type_eq(tx, ty) && expr_eq(ix, iy),
        (
            StmtKind::Assign {
                target: tx,
                value: vx,
            },
            StmtKind::Assign {
                target: ty,
                value: vy,
            },
        ) => expr_eq(tx, ty) && expr_eq(vx, vy),
        (StmtKind::Expr(x), StmtKind::Expr(y)) => expr_eq(x, y),
        (
            StmtKind::If {
                cond: cx,
                then_block: tx,
                else_block: ex,
            },
            StmtKind::If {
                cond: cy,
                then_block: ty,
                else_block: ey,
            },
        ) => {
            expr_eq(cx, cy)
                && block_eq(tx, ty)
                && match (ex, ey) {
                    (None, None) => true,
                    (Some(bx), Some(by)) => block_eq(bx, by),
                    _ => false,
                }
        }
        (
            StmtKind::While { cond: cx, body: bx },
            StmtKind::While { cond: cy, body: by },
        ) => expr_eq(cx, cy) && block_eq(bx, by),
        (StmtKind::Scope { body: bx }, StmtKind::Scope { body: by }) => block_eq(bx, by),
        (StmtKind::Return(x), StmtKind::Return(y)) => match (x, y) {
            (None, None) => true,
            (Some(ex), Some(ey)) => expr_eq(ex, ey),
            _ => false,
        },
        (StmtKind::Break, StmtKind::Break) => true,
        (StmtKind::Continue, StmtKind::Continue) => true,
        _ => false,
    }
}

fn expr_eq(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::IntLit(x), ExprKind::IntLit(y)) => x == y,
        (ExprKind::FloatLit(x), ExprKind::FloatLit(y)) => x.to_bits() == y.to_bits(),
        (ExprKind::BoolLit(x), ExprKind::BoolLit(y)) => x == y,
        (ExprKind::StringLit(x), ExprKind::StringLit(y)) => x == y,
        (ExprKind::UnitLit, ExprKind::UnitLit) => true,
        (ExprKind::Ident(x), ExprKind::Ident(y)) => x == y,
        (
            ExprKind::Unary { op: ox, expr: ex },
            ExprKind::Unary { op: oy, expr: ey },
        ) => ox == oy && expr_eq(ex, ey),
        (
            ExprKind::Binary {
                op: ox,
                lhs: lx,
                rhs: rx,
            },
            ExprKind::Binary {
                op: oy,
                lhs: ly,
                rhs: ry,
            },
        ) => ox == oy && expr_eq(lx, ly) && expr_eq(rx, ry),
        (
            ExprKind::Borrow {
                mutable: mx,
                expr: ex,
            },
            ExprKind::Borrow {
                mutable: my,
                expr: ey,
            },
        ) => mx == my && expr_eq(ex, ey),
        (ExprKind::Deref(x), ExprKind::Deref(y)) => expr_eq(x, y),
        (
            ExprKind::Call {
                callee: cx,
                args: ax,
                ..
            },
            ExprKind::Call {
                callee: cy,
                args: ay,
                ..
            },
        ) => cx == cy && ax.len() == ay.len() && ax.iter().zip(ay).all(|(x, y)| expr_eq(x, y)),
        (
            ExprKind::SimdAssociatedCall {
                ty: tx,
                method: mx,
                args: ax,
            },
            ExprKind::SimdAssociatedCall {
                ty: ty_b,
                method: my,
                args: ay,
            },
        ) => {
            type_eq(tx, ty_b)
                && mx == my
                && ax.len() == ay.len()
                && ax.iter().zip(ay).all(|(x, y)| expr_eq(x, y))
        }
        (
            ExprKind::StructLit {
                name: nx,
                fields: fx,
                ..
            },
            ExprKind::StructLit {
                name: ny,
                fields: fy,
                ..
            },
        ) => {
            nx == ny
                && fx.len() == fy.len()
                && fx
                    .iter()
                    .zip(fy)
                    .all(|((kx, vx), (ky, vy))| kx == ky && expr_eq(vx, vy))
        }
        (
            ExprKind::FieldAccess { base: bx, field: fx },
            ExprKind::FieldAccess { base: by, field: fy },
        ) => fx == fy && expr_eq(bx, by),
        (ExprKind::ArrayLit(x), ExprKind::ArrayLit(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(ex, ey)| expr_eq(ex, ey))
        }
        (
            ExprKind::ArrayRepeat { value: vx, len: lx },
            ExprKind::ArrayRepeat { value: vy, len: ly },
        ) => lx == ly && expr_eq(vx, vy),
        (
            ExprKind::Index {
                base: bx,
                index: ix,
            },
            ExprKind::Index {
                base: by,
                index: iy,
            },
        ) => expr_eq(bx, by) && expr_eq(ix, iy),
        (
            ExprKind::Cast { expr: ex, ty: tx },
            ExprKind::Cast { expr: ey, ty },
        ) => expr_eq(ex, ey) && type_eq(tx, ty),
        _ => false,
    }
}
