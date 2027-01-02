mod borrows_and_loops;
mod moves_and_patterns;
mod origins;
mod place_projections;

use std::collections::HashMap;

use ichor_ast::*;
use ichor_span::Span;
use ichor_typeck::{FnSig, Type, TypedProgram};

pub(super) fn empty_typed() -> TypedProgram {
    TypedProgram {
        structs: HashMap::new(),
        enums: HashMap::new(),
        functions: HashMap::new(),
        statics: HashMap::new(),
        trait_impls: HashMap::new(),
        effects: HashMap::new(),
        effect_impls: HashMap::new(),
        fn_needs: HashMap::new(),
        fn_fails: HashMap::new(),
        fails_result_enums: HashMap::new(),
        try_catch_err_types: HashMap::new(),
        expr_types: HashMap::new(),
        pattern_binding_types: HashMap::new(),
        method_resolutions: HashMap::new(),
        method_receiver_modes: HashMap::new(),
        warnings: Vec::new(),
        lowered_program: None,
    }
}

pub(super) fn mk_expr(id: u32, kind: ExprKind, span: Span) -> Expr {
    Expr {
        module_id: ModuleId::ROOT,
        id: LocalExprId(id),
        kind,
        span,
    }
}

pub(super) fn mk_fn(name: &str, params: Vec<Param>, stmts: Vec<Stmt>, tail_expr: Option<Expr>) -> FnDef {
    FnDef {
        name: name.to_string(),
        visibility: Visibility::Private,
        is_unsafe: false,
        is_async: false,
        is_const: false,
        generics: Vec::new(),
        where_bounds: Vec::new(),
        params,
        return_type: None,
        fails: Vec::new(),
        needs: Vec::new(),
        attrs: Vec::new(),
        body: Block {
            stmts,
            tail_expr: tail_expr.map(Box::new),
            span: Span::new(0, 100),
        },
        span: Span::new(0, 100),
    }
}

pub(super) fn view_i64() -> Type {
    Type::Ref {
        mutable: false,
        inner: Box::new(Type::I64),
    }
}

pub(super) fn mk_param_ast(name: &str, mutable: bool) -> Param {
    Param {
        name: name.to_string(),
        mutable,
        mode: ParamMode::default(),
        ty: TypeExpr {
            kind: TypeExprKind::Named("i64".to_string()),
            span: Span::dummy(),
        },
        span: Span::dummy(),
    }
}

pub(super) fn register_fn_sig(typed: &mut TypedProgram, name: &str, params: Vec<(&str, bool, Type)>) {
    typed.functions.insert(
        name.to_string(),
        FnSig {
            name: name.to_string(),
            is_unsafe: false,
            is_extern: false,
            extern_abi: None,
            is_async: false,
            params: params
                .into_iter()
                .map(|(n, m, t)| (n.to_string(), m, t))
                .collect(),
            return_type: Type::Unit,
            multiversion: None,
            fast_math: false,
            span: Span::dummy(),
        },
    );
}
