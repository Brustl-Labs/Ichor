use ichor_ast::*;
use ichor_span::Diagnostic;

/// Deterministic 128-bit content/semantic fingerprint used by the red-green query engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Fingerprint(pub u64, pub u64);

impl Fingerprint {
    pub const ZERO: Fingerprint = Fingerprint(0, 0);

    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[..8].copy_from_slice(&self.0.to_le_bytes());
        out[8..].copy_from_slice(&self.1.to_le_bytes());
        out
    }

    pub fn from_le_bytes(bytes: [u8; 16]) -> Self {
        let lo = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let hi = u64::from_le_bytes(bytes[8..].try_into().unwrap());
        Fingerprint(lo, hi)
    }
}

/// Fast deterministic two-lane 128-bit hasher (zero external dependencies).
#[derive(Debug, Clone)]
pub struct Hasher128 {
    h1: u64,
    h2: u64,
}

impl Default for Hasher128 {
    fn default() -> Self {
        Self::new()
    }
}

impl Hasher128 {
    pub fn new() -> Self {
        Self {
            h1: 0xcbf29ce484222325,
            h2: 0x84222325cbf29ce4,
        }
    }

    #[inline]
    pub fn write_u8(&mut self, b: u8) {
        self.h1 ^= b as u64;
        self.h1 = self.h1.wrapping_mul(0x100000001b3);
        self.h2 ^= (b as u64).wrapping_add(0x9e3779b97f4a7c15);
        self.h2 = self.h2.rotate_left(13).wrapping_mul(0xbf58476d1ce4e5b9);
    }

    #[inline]
    pub fn write_bool(&mut self, b: bool) {
        self.write_u8(if b { 1 } else { 0 });
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        self.write_bytes(&v.to_le_bytes());
    }

    #[inline]
    pub fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }

    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u8(b);
        }
    }

    pub fn write_str(&mut self, s: &str) {
        self.write_usize(s.len());
        self.write_bytes(s.as_bytes());
    }

    pub fn write_fingerprint(&mut self, fp: Fingerprint) {
        self.write_u64(fp.0);
        self.write_u64(fp.1);
    }

    pub fn finish(&self) -> Fingerprint {
        let mut a = self.h1 ^ (self.h2.rotate_left(31));
        a = (a ^ (a >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        a = (a ^ (a >> 27)).wrapping_mul(0x94d049bb133111eb);
        a ^= a >> 31;

        let mut b = self.h2 ^ (self.h1.rotate_right(29));
        b = (b ^ (b >> 30)).wrapping_mul(0x94d049bb133111eb);
        b = (b ^ (b >> 27)).wrapping_mul(0xbf58476d1ce4e5b9);
        b ^= b >> 31;

        Fingerprint(a, b)
    }
}

pub fn fingerprint_bytes(bytes: &[u8]) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_usize(bytes.len());
    h.write_bytes(bytes);
    h.finish()
}

pub fn fingerprint_str(s: &str) -> Fingerprint {
    fingerprint_bytes(s.as_bytes())
}

pub fn hash_type_expr(h: &mut Hasher128, ty: &TypeExpr) {
    match &ty.kind {
        TypeExprKind::Named(name) => {
            h.write_u8(1);
            h.write_str(name);
        }
        TypeExprKind::Unit => h.write_u8(2),
        TypeExprKind::Ref { mutable, inner } => {
            h.write_u8(3);
            h.write_bool(*mutable);
            hash_type_expr(h, inner);
        }
        TypeExprKind::RawPtr { mutable, inner } => {
            h.write_u8(4);
            h.write_bool(*mutable);
            hash_type_expr(h, inner);
        }
        TypeExprKind::Box(inner) => {
            h.write_u8(5);
            hash_type_expr(h, inner);
        }
        TypeExprKind::Array { elem, len } => {
            h.write_u8(6);
            h.write_usize(*len);
            hash_type_expr(h, elem);
        }
        TypeExprKind::Simd { elem, lanes } => {
            h.write_u8(7);
            h.write_usize(*lanes);
            hash_type_expr(h, elem);
        }
        TypeExprKind::Error => h.write_u8(8),
        TypeExprKind::Path(segs) => {
            h.write_u8(9);
            h.write_usize(segs.len());
            for s in segs {
                h.write_str(s);
            }
        }
        TypeExprKind::Generic { name, args } => {
            h.write_u8(10);
            h.write_str(name);
            h.write_usize(args.len());
            for arg in args {
                match arg {
                    TypeArg::Type(t) => {
                        h.write_u8(0);
                        hash_type_expr(h, t);
                    }
                    TypeArg::ConstInt(v) => {
                        h.write_u8(1);
                        h.write_i64(*v);
                    }
                }
            }
        }
        TypeExprKind::Tuple(elems) => {
            h.write_u8(11);
            h.write_usize(elems.len());
            for e in elems {
                hash_type_expr(h, e);
            }
        }
        TypeExprKind::Slice(inner) => {
            h.write_u8(12);
            hash_type_expr(h, inner);
        }
        TypeExprKind::FnPtr {
            params,
            ret,
            is_unsafe,
        } => {
            h.write_u8(13);
            h.write_u8(u8::from(*is_unsafe));
            h.write_usize(params.len());
            for p in params {
                hash_type_expr(h, p);
            }
            if let Some(r) = ret {
                h.write_u8(1);
                hash_type_expr(h, r);
            } else {
                h.write_u8(0);
            }
        }
    }
}

pub fn hash_param(h: &mut Hasher128, p: &Param) {
    h.write_str(&p.name);
    h.write_bool(p.mutable);
    h.write_u8(match p.mode {
        ParamMode::Borrow => 0,
        ParamMode::Mut => 1,
        ParamMode::Move => 2,
    });
    hash_type_expr(h, &p.ty);
}

pub fn hash_generic_param(h: &mut Hasher128, g: &GenericParam) {
    match g {
        GenericParam::Type { name, bounds, .. } => {
            h.write_u8(0);
            h.write_str(name);
            h.write_usize(bounds.len());
            for b in bounds {
                h.write_usize(b.len());
                for seg in b {
                    h.write_str(seg);
                }
            }
        }
        GenericParam::Const { name, ty, .. } => {
            h.write_u8(1);
            h.write_str(name);
            hash_type_expr(h, ty);
        }
    }
}

pub fn hash_attr(h: &mut Hasher128, a: &Attribute) {
    h.write_str(&a.name);
    h.write_usize(a.args.len());
    for arg in &a.args {
        h.write_str(arg);
    }
}

pub fn hash_struct_attrs(h: &mut Hasher128, attrs: &StructAttrs) {
    let repr_tag = match attrs.repr {
        ReprKind::Ichor => 0u8,
        ReprKind::C => 1u8,
        ReprKind::Packed => 2u8,
    };
    h.write_u8(repr_tag);
    match attrs.align {
        Some(a) => {
            h.write_u8(1);
            h.write_usize(a);
        }
        None => h.write_u8(0),
    }
    h.write_bool(attrs.layout_soa);
    h.write_usize(attrs.derives.len());
    for d in &attrs.derives {
        h.write_str(d);
    }
}

pub fn hash_visibility(h: &mut Hasher128, vis: Visibility) {
    h.write_u8(match vis {
        Visibility::Private => 0,
        Visibility::Pub => 1,
        Visibility::PubPkg => 2,
        Visibility::PubSuper => 3,
    });
}

pub fn hash_where_bounds(h: &mut Hasher128, where_bounds: &[(String, Vec<Vec<String>>)]) {
    h.write_usize(where_bounds.len());
    for (param, bounds) in where_bounds {
        h.write_str(param);
        h.write_usize(bounds.len());
        for b in bounds {
            h.write_usize(b.len());
            for seg in b {
                h.write_str(seg);
            }
        }
    }
}

/// Hashes only a function's public signature (ignoring body and byte-offset spans).
pub fn hash_fn_sig_semantic(h: &mut Hasher128, f: &FnDef) {
    h.write_u8(0x10);
    hash_visibility(h, f.visibility);
    h.write_str(&f.name);
    h.write_bool(f.is_unsafe);
    h.write_bool(f.is_async);
    h.write_bool(f.is_const);
    h.write_usize(f.attrs.len());
    for a in &f.attrs {
        hash_attr(h, a);
    }
    h.write_usize(f.generics.len());
    for g in &f.generics {
        hash_generic_param(h, g);
    }
    h.write_usize(f.params.len());
    for p in &f.params {
        hash_param(h, p);
    }
    match &f.return_type {
        Some(rt) => {
            h.write_u8(1);
            hash_type_expr(h, rt);
        }
        None => h.write_u8(0),
    }
    h.write_usize(f.fails.len());
    for ft in &f.fails {
        hash_type_expr(h, ft);
    }
    h.write_usize(f.needs.len());
    for n in &f.needs {
        h.write_usize(n.len());
        for seg in n {
            h.write_str(seg);
        }
    }
    hash_where_bounds(h, &f.where_bounds);
}

pub fn hash_fn_sig_def_semantic(h: &mut Hasher128, f: &FnSigDef) {
    h.write_u8(0x15);
    h.write_str(&f.name);
    h.write_bool(f.is_unsafe);
    h.write_bool(f.is_async);
    h.write_bool(f.is_const);
    h.write_usize(f.attrs.len());
    for a in &f.attrs {
        hash_attr(h, a);
    }
    h.write_usize(f.generics.len());
    for g in &f.generics {
        hash_generic_param(h, g);
    }
    h.write_usize(f.params.len());
    for p in &f.params {
        hash_param(h, p);
    }
    match &f.return_type {
        Some(rt) => {
            h.write_u8(1);
            hash_type_expr(h, rt);
        }
        None => h.write_u8(0),
    }
    h.write_usize(f.fails.len());
    for ft in &f.fails {
        hash_type_expr(h, ft);
    }
    h.write_usize(f.needs.len());
    for n in &f.needs {
        h.write_usize(n.len());
        for seg in n {
            h.write_str(seg);
        }
    }
}

pub fn hash_struct_def_semantic(h: &mut Hasher128, s: &StructDef) {
    h.write_u8(0x11);
    h.write_str(&s.name);
    h.write_usize(s.generics.len());
    for g in &s.generics {
        hash_generic_param(h, g);
    }
    hash_struct_attrs(h, &s.attrs);
    match &s.kind {
        StructKind::Named => h.write_u8(0),
        StructKind::Tuple(tys) => {
            h.write_u8(1);
            h.write_usize(tys.len());
            for t in tys {
                hash_type_expr(h, t);
            }
        }
        StructKind::Unit => h.write_u8(2),
    }
    h.write_usize(s.fields.len());
    for f in &s.fields {
        h.write_str(&f.name);
        hash_type_expr(h, &f.ty);
    }
}

pub fn hash_enum_def_semantic(h: &mut Hasher128, e: &EnumDef) {
    h.write_u8(0x16);
    h.write_str(&e.name);
    h.write_usize(e.generics.len());
    for g in &e.generics {
        hash_generic_param(h, g);
    }
    hash_struct_attrs(h, &e.attrs);
    h.write_usize(e.variants.len());
    for v in &e.variants {
        h.write_str(&v.name);
        match &v.kind {
            VariantKind::Unit => h.write_u8(0),
            VariantKind::Tuple(tys) => {
                h.write_u8(1);
                h.write_usize(tys.len());
                for t in tys {
                    hash_type_expr(h, t);
                }
            }
            VariantKind::Struct(fields) => {
                h.write_u8(2);
                h.write_usize(fields.len());
                for f in fields {
                    h.write_str(&f.name);
                    hash_type_expr(h, &f.ty);
                }
            }
        }
    }
}

pub fn hash_type_alias_semantic(h: &mut Hasher128, ta: &TypeAliasDef) {
    h.write_u8(0x17);
    h.write_str(&ta.name);
    h.write_usize(ta.generics.len());
    for g in &ta.generics {
        hash_generic_param(h, g);
    }
    hash_type_expr(h, &ta.ty);
}

pub fn hash_effect_def_semantic(h: &mut Hasher128, ef: &EffectDef) {
    h.write_u8(0x18);
    h.write_str(&ef.name);
    h.write_usize(ef.generics.len());
    for g in &ef.generics {
        hash_generic_param(h, g);
    }
    h.write_usize(ef.operations.len());
    for op in &ef.operations {
        hash_fn_sig_def_semantic(h, op);
    }
}

pub fn hash_extern_fn_semantic(h: &mut Hasher128, ef: &ExternFnDecl) {
    h.write_u8(0x12);
    h.write_str(&ef.abi);
    h.write_str(&ef.name);
    h.write_usize(ef.params.len());
    for p in &ef.params {
        hash_param(h, p);
    }
    match &ef.return_type {
        Some(rt) => {
            h.write_u8(1);
            hash_type_expr(h, rt);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_static_sig_semantic(h: &mut Hasher128, st: &StaticDef) {
    h.write_u8(0x13);
    h.write_str(&st.name);
    h.write_bool(st.mutable);
    hash_type_expr(h, &st.ty);
}

pub fn hash_trait_impl_semantic(h: &mut Hasher128, ti: &TraitImplDef) {
    h.write_u8(0x14);
    h.write_bool(ti.is_unsafe);
    h.write_bool(ti.is_negative);
    h.write_u8(match ti.trait_kind {
        MarkerTrait::Send => 0,
        MarkerTrait::Sync => 1,
    });
    h.write_str(&ti.target_type);
}

pub fn hash_pattern(h: &mut Hasher128, pat: &Pattern) {
    // Intentionally excludes `pat.span` for span-independent semantic fingerprinting.
    match &pat.kind {
        PatternKind::Wildcard => h.write_u8(1),
        PatternKind::Binding { name, mutable } => {
            h.write_u8(2);
            h.write_str(name);
            h.write_bool(*mutable);
        }
        PatternKind::IntLit(v) => {
            h.write_u8(3);
            h.write_i64(*v);
        }
        PatternKind::FloatLit(v) => {
            h.write_u8(4);
            h.write_u64(v.to_bits());
        }
        PatternKind::CharLit(c) => {
            h.write_u8(5);
            h.write_u32(*c as u32);
        }
        PatternKind::StringLit(s) => {
            h.write_u8(6);
            h.write_str(s);
        }
        PatternKind::BoolLit(b) => {
            h.write_u8(7);
            h.write_bool(*b);
        }
        PatternKind::Range {
            start,
            end,
            inclusive,
        } => {
            h.write_u8(8);
            h.write_i64(*start);
            h.write_i64(*end);
            h.write_bool(*inclusive);
        }
        PatternKind::Or(pats) => {
            h.write_u8(9);
            h.write_usize(pats.len());
            for p in pats {
                hash_pattern(h, p);
            }
        }
        PatternKind::Tuple(pats) => {
            h.write_u8(10);
            h.write_usize(pats.len());
            for p in pats {
                hash_pattern(h, p);
            }
        }
        PatternKind::Slice(pats) => {
            h.write_u8(11);
            h.write_usize(pats.len());
            for p in pats {
                hash_pattern(h, p);
            }
        }
        PatternKind::Path(segs) => {
            h.write_u8(12);
            h.write_usize(segs.len());
            for s in segs {
                h.write_str(s);
            }
        }
        PatternKind::TupleVariant { path, fields } => {
            h.write_u8(13);
            h.write_usize(path.len());
            for s in path {
                h.write_str(s);
            }
            h.write_usize(fields.len());
            for f in fields {
                hash_pattern(h, f);
            }
        }
        PatternKind::StructVariant {
            path,
            fields,
            has_rest,
        } => {
            h.write_u8(14);
            h.write_usize(path.len());
            for s in path {
                h.write_str(s);
            }
            h.write_bool(*has_rest);
            h.write_usize(fields.len());
            for (fname, fpat) in fields {
                h.write_str(fname);
                match fpat {
                    Some(p) => {
                        h.write_u8(1);
                        hash_pattern(h, p);
                    }
                    None => h.write_u8(0),
                }
            }
        }
    }
}

pub fn hash_block_semantic(h: &mut Hasher128, block: &Block) {
    h.write_usize(block.stmts.len());
    for stmt in &block.stmts {
        hash_stmt_semantic(h, stmt);
    }
    match &block.tail_expr {
        Some(e) => {
            h.write_u8(1);
            hash_expr_semantic(h, e);
        }
        None => h.write_u8(0),
    }
}

pub fn hash_stmt_semantic(h: &mut Hasher128, stmt: &Stmt) {
    match &stmt.kind {
        StmtKind::Let {
            name,
            mutable,
            ty,
            init,
        } => {
            h.write_u8(1);
            h.write_str(name);
            h.write_bool(*mutable);
            match ty {
                Some(t) => {
                    h.write_u8(1);
                    hash_type_expr(h, t);
                }
                None => h.write_u8(0),
            }
            hash_expr_semantic(h, init);
        }
        StmtKind::Assign { target, value } => {
            h.write_u8(2);
            hash_expr_semantic(h, target);
            hash_expr_semantic(h, value);
        }
        StmtKind::Expr(e) => {
            h.write_u8(3);
            hash_expr_semantic(h, e);
        }
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            h.write_u8(4);
            hash_expr_semantic(h, cond);
            hash_block_semantic(h, then_block);
            match else_block {
                Some(eb) => {
                    h.write_u8(1);
                    hash_block_semantic(h, eb);
                }
                None => h.write_u8(0),
            }
        }
        StmtKind::While { cond, body } => {
            h.write_u8(5);
            hash_expr_semantic(h, cond);
            hash_block_semantic(h, body);
        }
        StmtKind::Scope { body } => {
            h.write_u8(6);
            hash_block_semantic(h, body);
        }
        StmtKind::Return(expr) => {
            h.write_u8(7);
            match expr {
                Some(e) => {
                    h.write_u8(1);
                    hash_expr_semantic(h, e);
                }
                None => h.write_u8(0),
            }
        }
        StmtKind::Break => h.write_u8(8),
        StmtKind::Continue => h.write_u8(9),
        StmtKind::Error => h.write_u8(10),
        StmtKind::LetPat { pat, ty, init } => {
            h.write_u8(11);
            hash_pattern(h, pat);
            match ty {
                Some(t) => {
                    h.write_u8(1);
                    hash_type_expr(h, t);
                }
                None => h.write_u8(0),
            }
            hash_expr_semantic(h, init);
        }
        StmtKind::For { pat, iter, body } => {
            h.write_u8(12);
            hash_pattern(h, pat);
            hash_expr_semantic(h, iter);
            hash_block_semantic(h, body);
        }
        StmtKind::Loop { body } => {
            h.write_u8(13);
            hash_block_semantic(h, body);
        }
        StmtKind::BreakVal(opt) => {
            h.write_u8(14);
            if let Some(e) = opt {
                h.write_u8(1);
                hash_expr_semantic(h, e);
            } else {
                h.write_u8(0);
            }
        }
    }
}

pub fn hash_expr_semantic(h: &mut Hasher128, expr: &Expr) {
    // Intentionally excludes `expr.id` and `expr.span` so edits to other functions
    // in the same file do not shift fingerprints of unchanged functions.
    match &expr.kind {
        ExprKind::IntLit(v) => {
            h.write_u8(1);
            h.write_i64(*v);
        }
        ExprKind::FloatLit(v) => {
            h.write_u8(2);
            h.write_u64(v.to_bits());
        }
        ExprKind::BoolLit(v) => {
            h.write_u8(3);
            h.write_bool(*v);
        }
        ExprKind::UnitLit => h.write_u8(4),
        ExprKind::Ident(s) => {
            h.write_u8(5);
            h.write_str(s);
        }
        ExprKind::Unary { op, expr } => {
            h.write_u8(6);
            h.write_u8(match op {
                UnaryOp::Neg => 0,
                UnaryOp::Not => 1,
                UnaryOp::BitNot => 2,
            });
            hash_expr_semantic(h, expr);
        }
        ExprKind::Binary { op, lhs, rhs } => {
            h.write_u8(7);
            h.write_u8(match op {
                BinaryOp::Add => 0,
                BinaryOp::Sub => 1,
                BinaryOp::Mul => 2,
                BinaryOp::Div => 3,
                BinaryOp::Rem => 4,
                BinaryOp::Eq => 5,
                BinaryOp::Ne => 6,
                BinaryOp::Lt => 7,
                BinaryOp::Le => 8,
                BinaryOp::Gt => 9,
                BinaryOp::Ge => 10,
                BinaryOp::And => 11,
                BinaryOp::Or => 12,
                BinaryOp::BitAnd => 13,
                BinaryOp::BitOr => 14,
                BinaryOp::BitXor => 15,
                BinaryOp::Shl => 16,
                BinaryOp::Shr => 17,
            });
            hash_expr_semantic(h, lhs);
            hash_expr_semantic(h, rhs);
        }
        ExprKind::Borrow { mutable, expr } => {
            h.write_u8(8);
            h.write_bool(*mutable);
            hash_expr_semantic(h, expr);
        }
        ExprKind::Deref(inner) => {
            h.write_u8(9);
            hash_expr_semantic(h, inner);
        }
        ExprKind::Call {
            callee,
            type_args,
            args,
        } => {
            h.write_u8(10);
            h.write_str(callee);
            h.write_usize(type_args.len());
            for ta in type_args {
                hash_type_expr(h, ta);
            }
            h.write_usize(args.len());
            for a in args {
                hash_expr_semantic(h, a);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            h.write_u8(40);
            hash_expr_semantic(h, callee);
            h.write_usize(args.len());
            for a in args {
                hash_expr_semantic(h, a);
            }
        }
        ExprKind::SimdAssociatedCall { ty, method, args } => {
            h.write_u8(11);
            hash_type_expr(h, ty);
            h.write_str(method);
            h.write_usize(args.len());
            for a in args {
                hash_expr_semantic(h, a);
            }
        }
        ExprKind::StructLit {
            name,
            type_args,
            fields,
        } => {
            h.write_u8(12);
            h.write_str(name);
            h.write_usize(type_args.len());
            for ta in type_args {
                hash_type_expr(h, ta);
            }
            h.write_usize(fields.len());
            for (fname, fexpr) in fields {
                h.write_str(fname);
                hash_expr_semantic(h, fexpr);
            }
        }
        ExprKind::EnumVariant {
            enum_name,
            variant,
            fields,
        } => {
            h.write_u8(41);
            h.write_bool(enum_name.is_some());
            if let Some(en) = enum_name {
                h.write_str(en);
            }
            h.write_str(variant);
            match fields {
                EnumVariantInit::Unit => h.write_u8(0),
                EnumVariantInit::Tuple(es) => {
                    h.write_u8(1);
                    h.write_usize(es.len());
                    for e in es {
                        hash_expr_semantic(h, e);
                    }
                }
                EnumVariantInit::Struct(fs) => {
                    h.write_u8(2);
                    h.write_usize(fs.len());
                    for (fnm, fe) in fs {
                        h.write_str(fnm);
                        hash_expr_semantic(h, fe);
                    }
                }
            }
        }
        ExprKind::FieldAccess { base, field } => {
            h.write_u8(13);
            hash_expr_semantic(h, base);
            h.write_str(field);
        }
        ExprKind::ArrayLit(elems) => {
            h.write_u8(14);
            h.write_usize(elems.len());
            for e in elems {
                hash_expr_semantic(h, e);
            }
        }
        ExprKind::ArrayRepeat { value, len } => {
            h.write_u8(15);
            h.write_usize(*len);
            hash_expr_semantic(h, value);
        }
        ExprKind::Index { base, index } => {
            h.write_u8(16);
            hash_expr_semantic(h, base);
            hash_expr_semantic(h, index);
        }
        ExprKind::Cast { expr, ty } => {
            h.write_u8(17);
            hash_expr_semantic(h, expr);
            hash_type_expr(h, ty);
        }
        ExprKind::UnsafeBlock(b) => {
            h.write_u8(18);
            hash_block_semantic(h, b);
        }
        ExprKind::Await(inner) => {
            h.write_u8(19);
            hash_expr_semantic(h, inner);
        }
        ExprKind::Error => h.write_u8(20),
        ExprKind::CharLit(c) => {
            h.write_u8(21);
            h.write_u32(*c as u32);
        }
        ExprKind::StringLit(s) => {
            h.write_u8(22);
            h.write_str(s);
        }
        ExprKind::StringInterp { parts, exprs } => {
            h.write_u8(23);
            h.write_usize(parts.len());
            for p in parts {
                h.write_str(p);
            }
            for e in exprs {
                hash_expr_semantic(h, e);
            }
        }
        ExprKind::PathExpr(segs) => {
            h.write_u8(24);
            h.write_usize(segs.len());
            for s in segs {
                h.write_str(s);
            }
        }
        ExprKind::Move(inner) => {
            h.write_u8(25);
            hash_expr_semantic(h, inner);
        }
        ExprKind::MutArg(inner) => {
            h.write_u8(26);
            hash_expr_semantic(h, inner);
        }
        ExprKind::MethodCall {
            receiver,
            method,
            args,
        } => {
            h.write_u8(27);
            hash_expr_semantic(h, receiver);
            h.write_str(method);
            h.write_usize(args.len());
            for a in args {
                hash_expr_semantic(h, a);
            }
        }
        ExprKind::PathCall {
            path,
            type_args,
            args,
        } => {
            h.write_u8(28);
            h.write_usize(path.len());
            for s in path {
                h.write_str(s);
            }
            h.write_usize(type_args.len());
            for arg in type_args {
                match arg {
                    TypeArg::Type(t) => {
                        h.write_u8(0);
                        hash_type_expr(h, t);
                    }
                    TypeArg::ConstInt(v) => {
                        h.write_u8(1);
                        h.write_i64(*v);
                    }
                }
            }
            h.write_usize(args.len());
            for a in args {
                hash_expr_semantic(h, a);
            }
        }
        ExprKind::Tuple(elems) => {
            h.write_u8(29);
            h.write_usize(elems.len());
            for e in elems {
                hash_expr_semantic(h, e);
            }
        }
        ExprKind::TupleIndex { base, index } => {
            h.write_u8(30);
            hash_expr_semantic(h, base);
            h.write_usize(*index);
        }
        ExprKind::Range {
            start,
            end,
            inclusive,
        } => {
            h.write_u8(31);
            h.write_bool(*inclusive);
            hash_expr_semantic(h, start);
            hash_expr_semantic(h, end);
        }
        ExprKind::Closure { params, body } => {
            h.write_u8(32);
            h.write_usize(params.len());
            for (name, ty) in params {
                h.write_str(name);
                match ty {
                    Some(t) => {
                        h.write_u8(1);
                        hash_type_expr(h, t);
                    }
                    None => h.write_u8(0),
                }
            }
            hash_expr_semantic(h, body);
        }
        ExprKind::Match { scrutinee, arms } => {
            h.write_u8(33);
            hash_expr_semantic(h, scrutinee);
            h.write_usize(arms.len());
            for arm in arms {
                hash_pattern(h, &arm.pat);
                match &arm.guard {
                    Some(g) => {
                        h.write_u8(1);
                        hash_expr_semantic(h, g);
                    }
                    None => h.write_u8(0),
                }
                hash_expr_semantic(h, &arm.body);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            h.write_u8(34);
            hash_expr_semantic(h, cond);
            hash_block_semantic(h, then_block);
            match else_branch {
                Some(eb) => {
                    h.write_u8(1);
                    hash_expr_semantic(h, eb);
                }
                None => h.write_u8(0),
            }
        }
        ExprKind::LoopExpr(b) => {
            h.write_u8(35);
            hash_block_semantic(h, b);
        }
        ExprKind::BlockExpr(b) => {
            h.write_u8(36);
            hash_block_semantic(h, b);
        }
        ExprKind::TryCatch {
            try_block,
            catch_pat,
            catch_block,
        } => {
            h.write_u8(37);
            hash_block_semantic(h, try_block);
            hash_pattern(h, catch_pat);
            hash_block_semantic(h, catch_block);
        }
        ExprKind::Provide { bindings, body } => {
            h.write_u8(38);
            h.write_usize(bindings.len());
            for (key_path, e) in bindings {
                h.write_usize(key_path.len());
                for seg in key_path {
                    h.write_str(seg);
                }
                hash_expr_semantic(h, e);
            }
            hash_block_semantic(h, body);
        }
        ExprKind::TryOp(inner) => {
            h.write_u8(39);
            hash_expr_semantic(h, inner);
        }
    }
}

/// Computes the semantic fingerprint of an entire function (signature + body, span-independent).
pub fn fingerprint_fn_body(f: &FnDef) -> Fingerprint {
    let mut h = Hasher128::new();
    hash_fn_sig_semantic(&mut h, f);
    hash_block_semantic(&mut h, &f.body);
    h.finish()
}

/// Computes the semantic fingerprint of a static initializer.
pub fn fingerprint_static_init(st: &StaticDef) -> Fingerprint {
    let mut h = Hasher128::new();
    hash_static_sig_semantic(&mut h, st);
    hash_expr_semantic(&mut h, &st.init);
    h.finish()
}

/// Computes the semantic fingerprint of a const initializer.
pub fn fingerprint_const_init(c: &ConstDef) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_u8(0x19);
    h.write_str(&c.name);
    hash_type_expr(&mut h, &c.ty);
    hash_expr_semantic(&mut h, &c.init);
    h.finish()
}

pub fn hash_diagnostic(h: &mut Hasher128, d: &Diagnostic) {
    h.write_str(d.code);
    h.write_str(d.severity.as_str());
    h.write_str(&d.message);
    h.write_usize(d.span.start);
    h.write_usize(d.span.end);
    match &d.file {
        Some(f) => {
            h.write_u8(1);
            h.write_str(f);
        }
        None => h.write_u8(0),
    }
    match &d.primary_label {
        Some(l) => {
            h.write_u8(1);
            h.write_str(l);
        }
        None => h.write_u8(0),
    }
    h.write_usize(d.secondary_spans.len());
    for s in &d.secondary_spans {
        h.write_usize(s.span.start);
        h.write_usize(s.span.end);
        h.write_str(&s.label);
    }
    h.write_usize(d.notes.len());
    for n in &d.notes {
        h.write_str(&n.message);
    }
}

pub fn fingerprint_diagnostics(diags: &[Diagnostic]) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_usize(diags.len());
    for d in diags {
        hash_diagnostic(&mut h, d);
    }
    h.finish()
}
