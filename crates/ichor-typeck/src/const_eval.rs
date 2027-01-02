use std::collections::{HashMap, HashSet};
use std::fmt;

use ichor_ast::{BinaryOp, Expr, ExprKind, TypeExpr, TypeExprKind, UnaryOp};

use crate::{StaticInfo, Type};

/// Evaluated compile-time scalar constant value for `const` and `static` initializers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ConstValue {
    Int(i64),
    Float(f64),
    Bool(bool),
    Char(char),
}

impl ConstValue {
    /// Converts a validated constant value into the `(init_int, init_float, init_bool)` tuple
    /// stored on `MirStatic`.
    pub fn to_mir_fields(self) -> (i64, f64, bool) {
        match self {
            ConstValue::Int(v) => (v, 0.0, false),
            ConstValue::Float(v) => (0, v, false),
            ConstValue::Bool(b) => (if b { 1 } else { 0 }, 0.0, b),
            ConstValue::Char(c) => (c as i64, 0.0, false),
        }
    }
}

/// Errors produced when evaluating a `const` or `static` initializer at compile time.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstEvalError {
    CyclicConst(String),
    DivisionByZero,
    ArithmeticOverflow,
    InvalidShiftCount { shift: i64, width: u32 },
    NonFiniteFloat,
    NonScalarType(Box<Type>),
    NonConstReference(String),
    UnsupportedCast { from: Box<Type>, to: Box<Type> },
    UnsupportedExpr(String),
}

impl fmt::Display for ConstEvalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConstEvalError::CyclicConst(name) => {
                write!(f, "cyclic constant definition involving `{}`", name)
            }
            ConstEvalError::DivisionByZero => {
                write!(f, "division or remainder by zero in constant expression")
            }
            ConstEvalError::ArithmeticOverflow => {
                write!(f, "arithmetic overflow in constant expression")
            }
            ConstEvalError::InvalidShiftCount { shift, width } => {
                write!(
                    f,
                    "invalid shift count `{}` for {}-bit integer in constant expression",
                    shift, width
                )
            }
            ConstEvalError::NonFiniteFloat => {
                write!(f, "non-finite floating-point value in constant expression")
            }
            ConstEvalError::NonScalarType(ty) => {
                write!(
                    f,
                    "unsupported non-scalar type `{}` in constant or static initializer",
                    ty
                )
            }
            ConstEvalError::NonConstReference(name) => {
                write!(
                    f,
                    "cannot reference non-const static `{}` in constant or static initializer",
                    name
                )
            }
            ConstEvalError::UnsupportedCast { from, to } => {
                write!(
                    f,
                    "unsupported cast from `{}` to `{}` in constant expression",
                    from, to
                )
            }
            ConstEvalError::UnsupportedExpr(desc) => {
                write!(f, "unsupported expression in constant or static initializer: {}", desc)
            }
        }
    }
}

/// Returns `true` if `ty` is a supported scalar type for compile-time constant evaluation.
pub fn is_const_scalar_type(ty: &Type) -> bool {
    ty.is_integer() || ty.is_float() || matches!(ty, Type::Bool | Type::Char)
}

fn int_bit_width(ty: &Type) -> Option<u32> {
    match ty {
        Type::I8 | Type::U8 => Some(8),
        Type::I16 | Type::U16 => Some(16),
        Type::I32 | Type::U32 => Some(32),
        Type::I64 | Type::U64 => Some(64),
        _ => None,
    }
}

/// Normalizes an integer value to the bit width and signedness of `ty`.
fn normalize_int(val: i64, ty: &Type) -> i64 {
    match ty {
        Type::I8 => (val as i8) as i64,
        Type::U8 => (val as u8) as i64,
        Type::I16 => (val as i16) as i64,
        Type::U16 => (val as u16) as i64,
        Type::I32 => (val as i32) as i64,
        Type::U32 => (val as u32) as i64,
        Type::I64 | Type::U64 => val,
        _ => val,
    }
}

fn normalize_float(val: f64, ty: &Type) -> Result<f64, ConstEvalError> {
    let out = match ty {
        Type::F32 => (val as f32) as f64,
        Type::F64 => val,
        _ => val,
    };
    if !out.is_finite() {
        return Err(ConstEvalError::NonFiniteFloat);
    }
    Ok(out)
}

fn resolve_scalar_type_expr(ty_expr: &TypeExpr) -> Option<Type> {
    match &ty_expr.kind {
        TypeExprKind::Named(name) => match name.as_str() {
            "i8" => Some(Type::I8),
            "u8" => Some(Type::U8),
            "i16" => Some(Type::I16),
            "u16" => Some(Type::U16),
            "i32" => Some(Type::I32),
            "u32" => Some(Type::U32),
            "i64" | "isize" => Some(Type::I64),
            "u64" | "usize" => Some(Type::U64),
            "f32" => Some(Type::F32),
            "f64" => Some(Type::F64),
            "bool" => Some(Type::Bool),
            "char" => Some(Type::Char),
            _ => None,
        },
        _ => None,
    }
}

/// Infers the scalar type of a constant expression when no concrete expected type is imposed
/// (for example, operands of comparisons or the source of a scalar cast).
fn infer_const_expr_type(
    expr: &Expr,
    hint: Option<&Type>,
    statics: &HashMap<String, StaticInfo>,
) -> Option<Type> {
    match &expr.kind {
        ExprKind::IntLit(_) => match hint {
            Some(t) if t.is_integer() => Some(t.clone()),
            _ => Some(Type::I64),
        },
        ExprKind::FloatLit(_) => match hint {
            Some(Type::F32) => Some(Type::F32),
            _ => Some(Type::F64),
        },
        ExprKind::BoolLit(_) => Some(Type::Bool),
        ExprKind::CharLit(_) => Some(Type::Char),
        ExprKind::Ident(name) => statics.get(name).map(|s| s.ty.clone()),
        ExprKind::PathExpr(segs) if segs.len() == 1 => {
            statics.get(&segs[0]).map(|s| s.ty.clone())
        }
        ExprKind::Cast { ty, .. } => resolve_scalar_type_expr(ty),
        ExprKind::Unary { expr: inner, .. } => infer_const_expr_type(inner, hint, statics),
        ExprKind::Binary { op, lhs, rhs } => match op {
            BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Lt
            | BinaryOp::Le
            | BinaryOp::Gt
            | BinaryOp::Ge
            | BinaryOp::And
            | BinaryOp::Or => Some(Type::Bool),
            BinaryOp::Add
            | BinaryOp::Sub
            | BinaryOp::Mul
            | BinaryOp::Div
            | BinaryOp::Rem
            | BinaryOp::BitAnd
            | BinaryOp::BitOr
            | BinaryOp::BitXor
            | BinaryOp::Shl
            | BinaryOp::Shr => {
                if let Some(h) = hint {
                    if h.is_numeric() {
                        return Some(h.clone());
                    }
                }
                let lhs_is_untyped_lit =
                    matches!(lhs.kind, ExprKind::IntLit(_) | ExprKind::FloatLit(_));
                if lhs_is_untyped_lit {
                    if let Some(rt) = infer_const_expr_type(rhs, None, statics) {
                        return Some(rt);
                    }
                }
                infer_const_expr_type(lhs, None, statics)
                    .or_else(|| infer_const_expr_type(rhs, None, statics))
            }
        },
        _ => None,
    }
}

/// Evaluates a compile-time constant expression for a `const` or `static` initializer.
///
/// `visiting` tracks currently active `const` item names to detect direct and mutual cycles.
pub fn eval_const_expr(
    expr: &Expr,
    expected_ty: &Type,
    statics: &HashMap<String, StaticInfo>,
    const_inits: &HashMap<String, &Expr>,
    visiting: &mut HashSet<String>,
) -> Result<ConstValue, ConstEvalError> {
    if !is_const_scalar_type(expected_ty) {
        return Err(ConstEvalError::NonScalarType(Box::new(expected_ty.clone())));
    }

    match &expr.kind {
        ExprKind::IntLit(v) => {
            if expected_ty.is_integer() {
                Ok(ConstValue::Int(normalize_int(*v, expected_ty)))
            } else {
                Err(ConstEvalError::UnsupportedExpr(format!(
                    "integer literal cannot initialize `{}`",
                    expected_ty
                )))
            }
        }
        ExprKind::FloatLit(v) => {
            if expected_ty.is_float() {
                Ok(ConstValue::Float(normalize_float(*v, expected_ty)?))
            } else {
                Err(ConstEvalError::UnsupportedExpr(format!(
                    "float literal cannot initialize `{}`",
                    expected_ty
                )))
            }
        }
        ExprKind::BoolLit(b) => {
            if *expected_ty == Type::Bool {
                Ok(ConstValue::Bool(*b))
            } else {
                Err(ConstEvalError::UnsupportedExpr(format!(
                    "bool literal cannot initialize `{}`",
                    expected_ty
                )))
            }
        }
        ExprKind::CharLit(c) => {
            if *expected_ty == Type::Char {
                Ok(ConstValue::Char(*c))
            } else {
                Err(ConstEvalError::UnsupportedExpr(format!(
                    "char literal cannot initialize `{}`",
                    expected_ty
                )))
            }
        }
        ExprKind::Ident(name) => eval_const_ident(name, statics, const_inits, visiting),
        ExprKind::PathExpr(segs) if segs.len() == 1 => {
            eval_const_ident(&segs[0], statics, const_inits, visiting)
        }
        ExprKind::Unary { op, expr: inner } => {
            let val = eval_const_expr(inner, expected_ty, statics, const_inits, visiting)?;
            match op {
                UnaryOp::Neg => match val {
                    ConstValue::Int(v) if expected_ty.is_signed_int() => {
                        Ok(ConstValue::Int(normalize_int(v.wrapping_neg(), expected_ty)))
                    }
                    ConstValue::Float(v) if expected_ty.is_float() => {
                        Ok(ConstValue::Float(normalize_float(-v, expected_ty)?))
                    }
                    _ => Err(ConstEvalError::UnsupportedExpr(format!(
                        "unary `-` on `{}`",
                        expected_ty
                    ))),
                },
                UnaryOp::Not => match val {
                    ConstValue::Bool(b) => Ok(ConstValue::Bool(!b)),
                    ConstValue::Int(v) if expected_ty.is_integer() => {
                        Ok(ConstValue::Int(normalize_int(!v, expected_ty)))
                    }
                    _ => Err(ConstEvalError::UnsupportedExpr(format!(
                        "unary `!` on `{}`",
                        expected_ty
                    ))),
                },
                UnaryOp::BitNot => match val {
                    ConstValue::Int(v) if expected_ty.is_integer() => {
                        Ok(ConstValue::Int(normalize_int(!v, expected_ty)))
                    }
                    _ => Err(ConstEvalError::UnsupportedExpr(format!(
                        "unary `~` on `{}`",
                        expected_ty
                    ))),
                },
            }
        }
        ExprKind::Binary { op, lhs, rhs } => {
            eval_const_binary(*op, lhs, rhs, expected_ty, statics, const_inits, visiting)
        }
        ExprKind::Cast { expr: inner, ty } => {
            let Some(target_ty) = resolve_scalar_type_expr(ty) else {
                return Err(ConstEvalError::NonScalarType(Box::new(expected_ty.clone())));
            };
            let source_ty = infer_const_expr_type(inner, None, statics).ok_or_else(|| {
                ConstEvalError::UnsupportedExpr("cannot determine source type of cast".to_string())
            })?;
            if !is_const_scalar_type(&source_ty) {
                return Err(ConstEvalError::UnsupportedCast {
                    from: Box::new(source_ty),
                    to: Box::new(target_ty),
                });
            }
            let src_val = eval_const_expr(inner, &source_ty, statics, const_inits, visiting)?;
            eval_scalar_cast(src_val, &source_ty, &target_ty)
        }
        ExprKind::Call { .. } | ExprKind::CallExpr { .. } | ExprKind::MethodCall { .. }
        | ExprKind::PathCall { .. } | ExprKind::SimdAssociatedCall { .. } => {
            Err(ConstEvalError::UnsupportedExpr("function or method call".to_string()))
        }
        ExprKind::StructLit { .. } => {
            Err(ConstEvalError::UnsupportedExpr("struct literal".to_string()))
        }
        ExprKind::ArrayLit(_) | ExprKind::ArrayRepeat { .. } => {
            Err(ConstEvalError::UnsupportedExpr("array literal".to_string()))
        }
        ExprKind::Tuple(_) => {
            Err(ConstEvalError::UnsupportedExpr("tuple literal".to_string()))
        }
        ExprKind::StringLit(_) | ExprKind::StringInterp { .. } => {
            Err(ConstEvalError::UnsupportedExpr("string literal".to_string()))
        }
        ExprKind::BlockExpr(_) | ExprKind::UnsafeBlock(_) => {
            Err(ConstEvalError::UnsupportedExpr("block expression".to_string()))
        }
        _ => Err(ConstEvalError::UnsupportedExpr(format!("{:?}", expr.kind))),
    }
}

fn eval_const_ident(
    name: &str,
    statics: &HashMap<String, StaticInfo>,
    const_inits: &HashMap<String, &Expr>,
    visiting: &mut HashSet<String>,
) -> Result<ConstValue, ConstEvalError> {
    let Some(info) = statics.get(name) else {
        return Err(ConstEvalError::UnsupportedExpr(format!(
            "unresolved identifier `{}`",
            name
        )));
    };
    if !info.is_const {
        return Err(ConstEvalError::NonConstReference(name.to_string()));
    }
    if let Some(cached) = info.init_value {
        return Ok(cached);
    }
    if !visiting.insert(name.to_string()) {
        return Err(ConstEvalError::CyclicConst(name.to_string()));
    }
    let result = match const_inits.get(name) {
        Some(init_expr) => eval_const_expr(init_expr, &info.ty, statics, const_inits, visiting),
        None => Err(ConstEvalError::UnsupportedExpr(format!(
            "missing initializer for constant `{}`",
            name
        ))),
    };
    visiting.remove(name);
    result
}

fn eval_const_binary(
    op: BinaryOp,
    lhs: &Expr,
    rhs: &Expr,
    expected_ty: &Type,
    statics: &HashMap<String, StaticInfo>,
    const_inits: &HashMap<String, &Expr>,
    visiting: &mut HashSet<String>,
) -> Result<ConstValue, ConstEvalError> {
    match op {
        BinaryOp::And | BinaryOp::Or => {
            let lval = eval_const_expr(lhs, &Type::Bool, statics, const_inits, visiting)?;
            let rval = eval_const_expr(rhs, &Type::Bool, statics, const_inits, visiting)?;
            match (lval, rval) {
                (ConstValue::Bool(a), ConstValue::Bool(b)) => Ok(ConstValue::Bool(match op {
                    BinaryOp::And => a && b,
                    BinaryOp::Or => a || b,
                    _ => unreachable!(),
                })),
                _ => Err(ConstEvalError::UnsupportedExpr(
                    "logical operator requires `bool` operands".to_string(),
                )),
            }
        }
        BinaryOp::Eq
        | BinaryOp::Ne
        | BinaryOp::Lt
        | BinaryOp::Le
        | BinaryOp::Gt
        | BinaryOp::Ge => {
            let lhs_is_untyped_lit =
                matches!(lhs.kind, ExprKind::IntLit(_) | ExprKind::FloatLit(_));
            let op_ty = if lhs_is_untyped_lit {
                infer_const_expr_type(rhs, None, statics)
                    .or_else(|| infer_const_expr_type(lhs, None, statics))
            } else {
                infer_const_expr_type(lhs, None, statics)
                    .or_else(|| infer_const_expr_type(rhs, None, statics))
            }
            .ok_or_else(|| {
                ConstEvalError::UnsupportedExpr(
                    "cannot determine operand type for comparison".to_string(),
                )
            })?;
            let lval = eval_const_expr(lhs, &op_ty, statics, const_inits, visiting)?;
            let rval = eval_const_expr(rhs, &op_ty, statics, const_inits, visiting)?;
            let res = match (lval, rval) {
                (ConstValue::Int(a), ConstValue::Int(b)) => {
                    if op_ty.is_unsigned() {
                        let (ua, ub) = (a as u64, b as u64);
                        match op {
                            BinaryOp::Eq => ua == ub,
                            BinaryOp::Ne => ua != ub,
                            BinaryOp::Lt => ua < ub,
                            BinaryOp::Le => ua <= ub,
                            BinaryOp::Gt => ua > ub,
                            BinaryOp::Ge => ua >= ub,
                            _ => unreachable!(),
                        }
                    } else {
                        match op {
                            BinaryOp::Eq => a == b,
                            BinaryOp::Ne => a != b,
                            BinaryOp::Lt => a < b,
                            BinaryOp::Le => a <= b,
                            BinaryOp::Gt => a > b,
                            BinaryOp::Ge => a >= b,
                            _ => unreachable!(),
                        }
                    }
                }
                (ConstValue::Float(a), ConstValue::Float(b)) => match op {
                    BinaryOp::Eq => a == b,
                    BinaryOp::Ne => a != b,
                    BinaryOp::Lt => a < b,
                    BinaryOp::Le => a <= b,
                    BinaryOp::Gt => a > b,
                    BinaryOp::Ge => a >= b,
                    _ => unreachable!(),
                },
                (ConstValue::Bool(a), ConstValue::Bool(b)) => match op {
                    BinaryOp::Eq => a == b,
                    BinaryOp::Ne => a != b,
                    _ => {
                        return Err(ConstEvalError::UnsupportedExpr(
                            "ordering comparison on `bool`".to_string(),
                        ))
                    }
                },
                (ConstValue::Char(a), ConstValue::Char(b)) => match op {
                    BinaryOp::Eq => a == b,
                    BinaryOp::Ne => a != b,
                    BinaryOp::Lt => a < b,
                    BinaryOp::Le => a <= b,
                    BinaryOp::Gt => a > b,
                    BinaryOp::Ge => a >= b,
                    _ => unreachable!(),
                },
                _ => {
                    return Err(ConstEvalError::UnsupportedExpr(
                        "mismatched operand types in comparison".to_string(),
                    ))
                }
            };
            Ok(ConstValue::Bool(res))
        }
        BinaryOp::Add
        | BinaryOp::Sub
        | BinaryOp::Mul
        | BinaryOp::Div
        | BinaryOp::Rem
        | BinaryOp::BitAnd
        | BinaryOp::BitOr
        | BinaryOp::BitXor
        | BinaryOp::Shl
        | BinaryOp::Shr => {
            let lval = eval_const_expr(lhs, expected_ty, statics, const_inits, visiting)?;
            let rval = eval_const_expr(rhs, expected_ty, statics, const_inits, visiting)?;
            match (lval, rval) {
                (ConstValue::Int(a), ConstValue::Int(b)) if expected_ty.is_integer() => {
                    eval_int_binary(op, a, b, expected_ty).map(ConstValue::Int)
                }
                (ConstValue::Float(a), ConstValue::Float(b)) if expected_ty.is_float() => {
                    let res = match op {
                        BinaryOp::Add => a + b,
                        BinaryOp::Sub => a - b,
                        BinaryOp::Mul => a * b,
                        BinaryOp::Div => a / b,
                        BinaryOp::Rem => a % b,
                        _ => {
                            return Err(ConstEvalError::UnsupportedExpr(format!(
                                "bitwise or shift operator `{:?}` on float",
                                op
                            )))
                        }
                    };
                    normalize_float(res, expected_ty).map(ConstValue::Float)
                }
                _ => Err(ConstEvalError::UnsupportedExpr(format!(
                    "binary operator `{:?}` on `{}`",
                    op, expected_ty
                ))),
            }
        }
    }
}

fn eval_int_binary(op: BinaryOp, a: i64, b: i64, ty: &Type) -> Result<i64, ConstEvalError> {
    match op {
        BinaryOp::Add => Ok(normalize_int(a.wrapping_add(b), ty)),
        BinaryOp::Sub => Ok(normalize_int(a.wrapping_sub(b), ty)),
        BinaryOp::Mul => Ok(normalize_int(a.wrapping_mul(b), ty)),
        BinaryOp::Div => {
            if b == 0 {
                return Err(ConstEvalError::DivisionByZero);
            }
            if ty.is_unsigned() {
                Ok(normalize_int(((a as u64) / (b as u64)) as i64, ty))
            } else {
                let res = match ty {
                    Type::I8 => (a as i8)
                        .checked_div(b as i8)
                        .map(|v| v as i64)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    Type::I16 => (a as i16)
                        .checked_div(b as i16)
                        .map(|v| v as i64)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    Type::I32 => (a as i32)
                        .checked_div(b as i32)
                        .map(|v| v as i64)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    Type::I64 => a
                        .checked_div(b)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    _ => unreachable!(),
                };
                Ok(normalize_int(res, ty))
            }
        }
        BinaryOp::Rem => {
            if b == 0 {
                return Err(ConstEvalError::DivisionByZero);
            }
            if ty.is_unsigned() {
                Ok(normalize_int(((a as u64) % (b as u64)) as i64, ty))
            } else {
                let res = match ty {
                    Type::I8 => (a as i8)
                        .checked_rem(b as i8)
                        .map(|v| v as i64)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    Type::I16 => (a as i16)
                        .checked_rem(b as i16)
                        .map(|v| v as i64)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    Type::I32 => (a as i32)
                        .checked_rem(b as i32)
                        .map(|v| v as i64)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    Type::I64 => a
                        .checked_rem(b)
                        .ok_or(ConstEvalError::ArithmeticOverflow)?,
                    _ => unreachable!(),
                };
                Ok(normalize_int(res, ty))
            }
        }
        BinaryOp::BitAnd => Ok(normalize_int(a & b, ty)),
        BinaryOp::BitOr => Ok(normalize_int(a | b, ty)),
        BinaryOp::BitXor => Ok(normalize_int(a ^ b, ty)),
        BinaryOp::Shl | BinaryOp::Shr => {
            let width = int_bit_width(ty).unwrap_or(64);
            let out_of_range = if ty.is_unsigned() {
                (b as u64) >= width as u64
            } else {
                b < 0 || b >= width as i64
            };
            if out_of_range {
                return Err(ConstEvalError::InvalidShiftCount { shift: b, width });
            }
            let shift = b as u32;
            match op {
                BinaryOp::Shl => Ok(normalize_int(a.wrapping_shl(shift), ty)),
                BinaryOp::Shr => {
                    let res = match ty {
                        Type::I8 => ((a as i8) >> shift) as i64,
                        Type::U8 => ((a as u8) >> shift) as i64,
                        Type::I16 => ((a as i16) >> shift) as i64,
                        Type::U16 => ((a as u16) >> shift) as i64,
                        Type::I32 => ((a as i32) >> shift) as i64,
                        Type::U32 => ((a as u32) >> shift) as i64,
                        Type::I64 => a >> shift,
                        Type::U64 => ((a as u64) >> shift) as i64,
                        _ => unreachable!(),
                    };
                    Ok(normalize_int(res, ty))
                }
                _ => unreachable!(),
            }
        }
        _ => Err(ConstEvalError::UnsupportedExpr(format!("{:?}", op))),
    }
}

fn eval_scalar_cast(
    val: ConstValue,
    from_ty: &Type,
    to_ty: &Type,
) -> Result<ConstValue, ConstEvalError> {
    match (val, to_ty) {
        (ConstValue::Int(v), t) if t.is_integer() => Ok(ConstValue::Int(normalize_int(v, t))),
        (ConstValue::Int(v), t) if t.is_float() => {
            let f = if from_ty.is_unsigned() {
                (v as u64) as f64
            } else {
                v as f64
            };
            normalize_float(f, t).map(ConstValue::Float)
        }
        (ConstValue::Float(v), t) if t.is_integer() => {
            if !v.is_finite() {
                return Err(ConstEvalError::NonFiniteFloat);
            }
            let i = if t.is_unsigned() {
                (v as u64) as i64
            } else {
                v as i64
            };
            Ok(ConstValue::Int(normalize_int(i, t)))
        }
        (ConstValue::Float(v), t) if t.is_float() => normalize_float(v, t).map(ConstValue::Float),
        (ConstValue::Bool(b), t) if t.is_integer() => {
            Ok(ConstValue::Int(if b { 1 } else { 0 }))
        }
        (ConstValue::Bool(b), t) if t.is_float() => {
            Ok(ConstValue::Float(if b { 1.0 } else { 0.0 }))
        }
        (ConstValue::Bool(b), Type::Bool) => Ok(ConstValue::Bool(b)),
        (ConstValue::Char(c), t) if t.is_integer() => {
            Ok(ConstValue::Int(normalize_int(c as i64, t)))
        }
        (ConstValue::Char(c), Type::Char) => Ok(ConstValue::Char(c)),
        (ConstValue::Int(v), Type::Char) => {
            let code = u32::try_from(v).ok().and_then(char::from_u32);
            match code {
                Some(c) => Ok(ConstValue::Char(c)),
                None => Err(ConstEvalError::UnsupportedCast {
                    from: Box::new(from_ty.clone()),
                    to: Box::new(to_ty.clone()),
                }),
            }
        }
        _ => Err(ConstEvalError::UnsupportedCast {
            from: Box::new(from_ty.clone()),
            to: Box::new(to_ty.clone()),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_program;
    use ichor_ast::{
        Block, ConstDef, FnDef, Item, Program, StaticDef, Stmt, StmtKind, Visibility,
    };
    use ichor_span::Span;

    fn mk_expr(id: u32, kind: ExprKind) -> Expr {
        Expr {
            module_id: ichor_ast::ModuleId(0),
            id: ichor_ast::LocalExprId(id),
            kind,
            span: Span::new(id as usize, id as usize + 1),
        }
    }

    fn named_ty(name: &str) -> TypeExpr {
        TypeExpr {
            kind: TypeExprKind::Named(name.to_string()),
            span: Span::dummy(),
        }
    }

    fn mk_const(name: &str, ty: &str, init: Expr) -> Item {
        Item::Const(ConstDef {
            visibility: Visibility::Private,
            name: name.to_string(),
            ty: named_ty(ty),
            init,
            span: Span::new(1, 10),
        })
    }

    fn mk_static(name: &str, mutable: bool, ty: &str, init: Expr) -> Item {
        Item::Static(StaticDef {
            visibility: Visibility::Private,
            mutable,
            name: name.to_string(),
            ty: named_ty(ty),
            init,
            span: Span::new(1, 10),
        })
    }

    fn bin(id: u32, op: BinaryOp, lhs: Expr, rhs: Expr) -> Expr {
        mk_expr(
            id,
            ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
        )
    }

    fn un(id: u32, op: UnaryOp, expr: Expr) -> Expr {
        mk_expr(
            id,
            ExprKind::Unary {
                op,
                expr: Box::new(expr),
            },
        )
    }

    #[test]
    fn evaluates_arithmetic_shifts_bitwise_logic_char_casts_and_chained_consts() {
        let prog = Program {
            items: vec![
                // const BASE: i64 = (10 + 5) * 2 - 4 / 2; => 28
                mk_const(
                    "BASE",
                    "i64",
                    bin(
                        10,
                        BinaryOp::Sub,
                        bin(
                            5,
                            BinaryOp::Mul,
                            bin(
                                3,
                                BinaryOp::Add,
                                mk_expr(1, ExprKind::IntLit(10)),
                                mk_expr(2, ExprKind::IntLit(5)),
                            ),
                            mk_expr(4, ExprKind::IntLit(2)),
                        ),
                        bin(
                            8,
                            BinaryOp::Div,
                            mk_expr(6, ExprKind::IntLit(4)),
                            mk_expr(7, ExprKind::IntLit(2)),
                        ),
                    ),
                ),
                // const SHIFTED: i64 = (1 << 5) >> 1; => 16
                mk_const(
                    "SHIFTED",
                    "i64",
                    bin(
                        15,
                        BinaryOp::Shr,
                        bin(
                            13,
                            BinaryOp::Shl,
                            mk_expr(11, ExprKind::IntLit(1)),
                            mk_expr(12, ExprKind::IntLit(5)),
                        ),
                        mk_expr(14, ExprKind::IntLit(1)),
                    ),
                ),
                // const CHAINED: i64 = BASE + SHIFTED; => 44
                mk_const(
                    "CHAINED",
                    "i64",
                    bin(
                        18,
                        BinaryOp::Add,
                        mk_expr(16, ExprKind::Ident("BASE".to_string())),
                        mk_expr(17, ExprKind::Ident("SHIFTED".to_string())),
                    ),
                ),
                // static FLAG: bool = !false && (BASE == 28); => true
                mk_static(
                    "FLAG",
                    false,
                    "bool",
                    bin(
                        25,
                        BinaryOp::And,
                        un(20, UnaryOp::Not, mk_expr(19, ExprKind::BoolLit(false))),
                        bin(
                            23,
                            BinaryOp::Eq,
                            mk_expr(21, ExprKind::Ident("BASE".to_string())),
                            mk_expr(22, ExprKind::IntLit(28)),
                        ),
                    ),
                ),
                // const LETTER: char = 'Z';
                mk_const("LETTER", "char", mk_expr(26, ExprKind::CharLit('Z'))),
                // const NARROW_I8: i8 = -128;
                mk_const(
                    "NARROW_I8",
                    "i8",
                    un(28, UnaryOp::Neg, mk_expr(27, ExprKind::IntLit(128))),
                ),
                // const NARROW_U8: u8 = (255 as u8) >> 4; => 15
                mk_const(
                    "NARROW_U8",
                    "u8",
                    bin(
                        32,
                        BinaryOp::Shr,
                        mk_expr(
                            30,
                            ExprKind::Cast {
                                expr: Box::new(mk_expr(29, ExprKind::IntLit(255))),
                                ty: named_ty("u8"),
                            },
                        ),
                        mk_expr(31, ExprKind::IntLit(4)),
                    ),
                ),
                // const CAST_F64: f64 = (CHAINED as f64) + 0.5; => 44.5
                mk_const(
                    "CAST_F64",
                    "f64",
                    bin(
                        36,
                        BinaryOp::Add,
                        mk_expr(
                            34,
                            ExprKind::Cast {
                                expr: Box::new(mk_expr(33, ExprKind::Ident("CHAINED".to_string()))),
                                ty: named_ty("f64"),
                            },
                        ),
                        mk_expr(35, ExprKind::FloatLit(0.5)),
                    ),
                ),
                // const BIT_NOT_U8: u8 = ~0; => 255
                mk_const(
                    "BIT_NOT_U8",
                    "u8",
                    un(38, UnaryOp::BitNot, mk_expr(37, ExprKind::IntLit(0))),
                ),
                // const SIGNED_SHR: i8 = -8 >> 1; => -4
                mk_const(
                    "SIGNED_SHR",
                    "i8",
                    bin(
                        42,
                        BinaryOp::Shr,
                        un(40, UnaryOp::Neg, mk_expr(39, ExprKind::IntLit(8))),
                        mk_expr(41, ExprKind::IntLit(1)),
                    ),
                ),
            ],
        };

        let typed = check_program(&prog).expect("valid const/static program should typecheck");
        assert_eq!(typed.statics["BASE"].init_value, Some(ConstValue::Int(28)));
        assert_eq!(
            typed.statics["SHIFTED"].init_value,
            Some(ConstValue::Int(16))
        );
        assert_eq!(
            typed.statics["CHAINED"].init_value,
            Some(ConstValue::Int(44))
        );
        assert_eq!(
            typed.statics["FLAG"].init_value,
            Some(ConstValue::Bool(true))
        );
        assert_eq!(
            typed.statics["LETTER"].init_value,
            Some(ConstValue::Char('Z'))
        );
        assert_eq!(
            typed.statics["NARROW_I8"].init_value,
            Some(ConstValue::Int(-128))
        );
        assert_eq!(
            typed.statics["NARROW_U8"].init_value,
            Some(ConstValue::Int(15))
        );
        assert_eq!(
            typed.statics["CAST_F64"].init_value,
            Some(ConstValue::Float(44.5))
        );
        assert_eq!(
            typed.statics["BIT_NOT_U8"].init_value,
            Some(ConstValue::Int(255))
        );
        assert_eq!(
            typed.statics["SIGNED_SHR"].init_value,
            Some(ConstValue::Int(-4))
        );
        assert_eq!(ConstValue::Char('Z').to_mir_fields(), ('Z' as i64, 0.0, false));
    }

    #[test]
    fn rejects_direct_and_mutual_const_cycles() {
        let direct = Program {
            items: vec![mk_const(
                "A",
                "i64",
                mk_expr(1, ExprKind::Ident("A".to_string())),
            )],
        };
        let errs = check_program(&direct).expect_err("direct const cycle must fail");
        assert!(
            errs.iter().any(|d| d.code == "E0266" && d.message.contains("cyclic")),
            "expected E0266 cyclic error, got {:?}",
            errs
        );

        let mutual = Program {
            items: vec![
                mk_const("A", "i64", mk_expr(1, ExprKind::Ident("B".to_string()))),
                mk_const("B", "i64", mk_expr(2, ExprKind::Ident("A".to_string()))),
            ],
        };
        let errs = check_program(&mutual).expect_err("mutual const cycle must fail");
        assert!(
            errs.iter().any(|d| d.code == "E0266" && d.message.contains("cyclic")),
            "expected E0266 cyclic error, got {:?}",
            errs
        );
    }

    #[test]
    fn rejects_div_zero_overflow_bad_shift_non_finite_non_const_and_calls() {
        // Division by zero
        let div_zero = Program {
            items: vec![mk_const(
                "D",
                "i64",
                bin(
                    3,
                    BinaryOp::Div,
                    mk_expr(1, ExprKind::IntLit(10)),
                    mk_expr(2, ExprKind::IntLit(0)),
                ),
            )],
        };
        let errs = check_program(&div_zero).expect_err("div by zero must fail");
        assert!(errs.iter().any(|d| d.code == "E0266"));

        // i64::MIN / -1 overflow
        let min_expr = bin(
            12,
            BinaryOp::Sub,
            un(10, UnaryOp::Neg, mk_expr(9, ExprKind::IntLit(i64::MAX))),
            mk_expr(11, ExprKind::IntLit(1)),
        );
        let min_div_neg1 = Program {
            items: vec![mk_const(
                "OVF",
                "i64",
                bin(
                    15,
                    BinaryOp::Div,
                    min_expr,
                    un(14, UnaryOp::Neg, mk_expr(13, ExprKind::IntLit(1))),
                ),
            )],
        };
        let errs = check_program(&min_div_neg1).expect_err("i64::MIN / -1 must fail");
        assert!(errs.iter().any(|d| d.code == "E0266"));

        // Out-of-range shift
        let bad_shift = Program {
            items: vec![mk_const(
                "SH",
                "i64",
                bin(
                    23,
                    BinaryOp::Shl,
                    mk_expr(21, ExprKind::IntLit(1)),
                    mk_expr(22, ExprKind::IntLit(64)),
                ),
            )],
        };
        let errs = check_program(&bad_shift).expect_err("shift >= 64 must fail");
        assert!(errs.iter().any(|d| d.code == "E0266"));

        // Non-finite float
        let non_finite = Program {
            items: vec![mk_const(
                "INF",
                "f64",
                bin(
                    33,
                    BinaryOp::Div,
                    mk_expr(31, ExprKind::FloatLit(1.0)),
                    mk_expr(32, ExprKind::FloatLit(0.0)),
                ),
            )],
        };
        let errs = check_program(&non_finite).expect_err("non-finite float must fail");
        assert!(errs.iter().any(|d| d.code == "E0266"));

        // Reference to non-const static
        let ref_static = Program {
            items: vec![
                mk_static("S", false, "i64", mk_expr(41, ExprKind::IntLit(5))),
                mk_const("C", "i64", mk_expr(42, ExprKind::Ident("S".to_string()))),
            ],
        };
        let errs = check_program(&ref_static).expect_err("const referencing static must fail");
        assert!(errs.iter().any(|d| d.code == "E0266"));

        // Function call in const initializer
        let call_init = Program {
            items: vec![
                Item::Function(FnDef {
                    attrs: Vec::new(),
                    visibility: Visibility::Private,
                    is_unsafe: false,
                    is_async: false,
                    is_const: false,
                    name: "helper".to_string(),
                    generics: Vec::new(),
                    params: Vec::new(),
                    return_type: Some(named_ty("i64")),
                    fails: Vec::new(),
                    needs: Vec::new(),
                    where_bounds: Vec::new(),
                    body: Block {
                        stmts: vec![Stmt {
                            kind: StmtKind::Return(Some(mk_expr(50, ExprKind::IntLit(7)))),
                            span: Span::dummy(),
                        }],
                        tail_expr: None,
                        span: Span::dummy(),
                    },
                    span: Span::dummy(),
                }),
                mk_const(
                    "BAD_CALL",
                    "i64",
                    mk_expr(
                        51,
                        ExprKind::Call {
                            callee: "helper".to_string(),
                            type_args: Vec::new(),
                            args: Vec::new(),
                        },
                    ),
                ),
            ],
        };
        let errs = check_program(&call_init).expect_err("call in const init must fail");
        assert!(errs.iter().any(|d| d.code == "E0266"));
    }
}
