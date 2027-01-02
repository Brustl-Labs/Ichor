use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use ichor_ast::*;
use ichor_span::{Diagnostic, DiagnosticCollector, Span, DEFAULT_MAX_ERRORS_PER_FILE};
use ichor_typeck::{
    EffectInfo, EnumInfo, EnumVariantInfo, FnSig, StaticInfo, StructInfo,
    TraitImplInfo, Type, TypeEnv, TypedProgram,
};

use crate::cache::{
    apply_query_delta, load_module_shard_cap_summary, load_module_shard_memos,
    load_module_shard_signature_only, load_query_delta, load_query_index, module_shard_path,
    save_module_shard, save_query_delta, save_query_index, CacheLoadError, CachedCapabilitySummary,
    CachedConstSig, CachedFileMeta, CachedFnSig, CachedImplSig, CachedModuleSignature,
    CachedStaticSig, CachedTraitMethodSig, CachedTraitSig, ModuleShardData, ModuleShardSummary,
    QueryDeltaData, QueryIndexData, CACHE_DELTA_FILENAME, CACHE_INDEX_FILENAME,
    CAP_FLAG_HAS_EXTERNAL_MOD, DELTA_COMPACT_MAX_REVISIONS, DELTA_COMPACT_MODULE_RATIO_DEN,
    DELTA_COMPACT_MODULE_RATIO_NUM, LEGACY_CACHE_FILENAME,
};
use crate::engine::{ModuleId, QueryCycleError, QueryKey, QueryRuntime, QueryStats, Revision};
use crate::fingerprint::{
    fingerprint_bytes, fingerprint_const_init, fingerprint_diagnostics, fingerprint_fn_body,
    fingerprint_static_init, hash_effect_def_semantic, hash_enum_def_semantic,
    hash_extern_fn_semantic, hash_fn_sig_def_semantic, hash_fn_sig_semantic, hash_generic_param,
    hash_static_sig_semantic, hash_struct_def_semantic, hash_trait_impl_semantic,
    hash_type_alias_semantic, hash_type_expr, Fingerprint, Hasher128,
};

/// Canonical `.ichor` source file extension.
pub const SOURCE_EXTENSION: &str = "ichor";

fn collect_const_inits_from_items<'a>(items: &'a [Item], out: &mut HashMap<String, &'a Expr>) {
    for item in items {
        match item {
            Item::Const(c) => {
                out.insert(c.name.clone(), &c.init);
            }
            Item::Mod(m) => {
                if let Some(sub) = &m.items {
                    collect_const_inits_from_items(sub, out);
                }
            }
            _ => {}
        }
    }
}

/// Callback used to resolve an `import a::b;` declaration from `current_file` to a `.ichor` path.
pub type ImportResolver<'a> =
    dyn Fn(&Path, &[String], Span) -> Result<PathBuf, Diagnostic> + Send + Sync + 'a;

/// Configuration for running the incremental parallel frontend pipeline.
#[derive(Debug, Clone)]
pub struct FrontendCheckOptions {
    pub cache_dir: Option<PathBuf>,
    pub compiler_version: String,
    pub max_errors_per_file: usize,
    pub parallel: bool,
}

impl Default for FrontendCheckOptions {
    fn default() -> Self {
        Self {
            cache_dir: None,
            compiler_version: env!("CARGO_PKG_VERSION").to_string(),
            max_errors_per_file: DEFAULT_MAX_ERRORS_PER_FILE,
            parallel: true,
        }
    }
}

/// Phase-level wall/cumulative timings in microseconds produced by the query frontend.
#[derive(Debug, Clone, Default)]
pub struct FrontendTimings {
    pub lex_us: u128,
    pub parse_us: u128,
    pub typeck_us: u128,
    pub borrowck_us: u128,
    pub total_us: u128,
}

/// Output of a frontend check invocation.
#[derive(Debug, Clone)]
pub struct FrontendCheckOutput {
    pub diagnostics: Vec<Diagnostic>,
    pub timings: FrontendTimings,
    pub stats: QueryStats,
    pub entry_id: ModuleId,
    pub topo_order: Vec<ModuleId>,
    pub module_files: Vec<PathBuf>,
    pub module_ids: HashMap<PathBuf, ModuleId>,
    /// Resolved cross-module symbol table built during `check_project`, if any.
    /// Downstream drivers can reuse this directly to avoid re-running symbol resolution.
    pub resolved_symbols: Option<Arc<ResolvedSymbols>>,
    /// Modules included in `resolved_symbols` (closed under transitive imports).
    pub resolved_symbols_modules: Vec<ModuleId>,
}

/// Output of incremental module graph discovery (used by LSP and frontend pipelines).
#[derive(Debug, Clone)]
pub struct ModuleGraphDiscovery {
    pub entry_id: ModuleId,
    pub topo_order: Vec<ModuleId>,
    pub module_files: Vec<PathBuf>,
    pub entry_import_diagnostics: Vec<Diagnostic>,
    pub cycle_diagnostics: Vec<Diagnostic>,
}

/// Default import resolver searching relative to `current_file` ancestors, `ICHOR_STD_PATH`, and CWD.
pub fn default_resolve_import(
    current_file: &Path,
    module_path: &[String],
    span: Span,
) -> Result<PathBuf, Diagnostic> {
    if module_path.is_empty() {
        return Err(
            Diagnostic::error("E0120", "empty import path", span)
                .with_file(current_file.display().to_string()),
        );
    }

    let mut rel = PathBuf::new();
    for seg in module_path {
        rel.push(seg);
    }
    let mut rel_mod = rel.clone();
    rel_mod.push("mod");
    rel_mod.set_extension(SOURCE_EXTENSION);
    rel.set_extension(SOURCE_EXTENSION);

    let mut dir_opt = current_file.parent();
    while let Some(dir) = dir_opt {
        let candidate = dir.join(&rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
        let candidate_mod = dir.join(&rel_mod);
        if candidate_mod.is_file() {
            return Ok(candidate_mod);
        }
        dir_opt = dir.parent();
    }

    if let Ok(std_root) = std::env::var("ICHOR_STD_PATH") {
        let candidate = PathBuf::from(&std_root).join(&rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
        let candidate_mod = PathBuf::from(&std_root).join(&rel_mod);
        if candidate_mod.is_file() {
            return Ok(candidate_mod);
        }
        if module_path.first().map(|s| s.as_str()) == Some("std") {
            let mut stripped = PathBuf::new();
            for seg in &module_path[1..] {
                stripped.push(seg);
            }
            let mut stripped_mod = stripped.clone();
            stripped_mod.push("mod");
            stripped_mod.set_extension(SOURCE_EXTENSION);
            stripped.set_extension(SOURCE_EXTENSION);
            let candidate2 = PathBuf::from(&std_root).join(&stripped);
            if candidate2.is_file() {
                return Ok(candidate2);
            }
            let candidate2_mod = PathBuf::from(&std_root).join(&stripped_mod);
            if candidate2_mod.is_file() {
                return Ok(candidate2_mod);
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        let candidate = cwd.join(&rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
        let candidate_mod = cwd.join(&rel_mod);
        if candidate_mod.is_file() {
            return Ok(candidate_mod);
        }
    }

    Err(Diagnostic::error(
        "E0121",
        format!(
            "cannot resolve module `{}` (looked for `{}`)",
            module_path.join("::"),
            rel.display()
        ),
        span,
    )
    .with_file(current_file.display().to_string()))
}

fn is_builtin_std_import(path: &[String], kind: &ImportKind) -> bool {
    if path.first().map(|s| s.as_str()) != Some("std") {
        return false;
    }
    match path.get(1).map(|s| s.as_str()) {
        Some("collections") => {
            path.len() == 2
                || matches!(
                    path.get(2).map(|s| s.as_str()),
                    Some("Vec" | "Map" | "Set" | "HashMap" | "String")
                )
                || !matches!(kind, ImportKind::Simple)
        }
        Some("io") => {
            path.len() == 2
                || matches!(path.get(2).map(|s| s.as_str()), Some("File" | "IoError"))
                || !matches!(kind, ImportKind::Simple)
        }
        Some("simd") => true,
        Some("sync") => {
            path.len() == 2
                || matches!(
                    path.get(2).map(|s| s.as_str()),
                    Some("Channel" | "Mutex" | "Atomic")
                )
        }
        _ => false,
    }
}

fn program_uses_normative_features(prog: &Program) -> bool {
    for item in &prog.items {
        match item {
            Item::Const(_)
            | Item::Mod(_)
            | Item::TypeAlias(_)
            | Item::Enum(_)
            | Item::Trait(_)
            | Item::Impl(_)
            | Item::Effect(_) => return true,
            Item::Import(imp) => {
                if !matches!(imp.kind, ImportKind::Simple)
                    || is_builtin_std_import(&imp.path, &imp.kind)
                {
                    return true;
                }
            }
            Item::Struct(s) => {
                if !s.generics.is_empty()
                    || s.kind != StructKind::Named
                    || !s.attrs.derives.is_empty()
                    || s.fields.iter().any(|f| type_expr_is_normative(&f.ty))
                {
                    return true;
                }
            }
            Item::Function(f) => {
                if !f.generics.is_empty()
                    || !f.fails.is_empty()
                    || !f.needs.is_empty()
                    || f.is_const
                    || f.params
                        .iter()
                        .any(|p| p.mode == ParamMode::Move || type_expr_is_normative(&p.ty))
                    || f.return_type.as_ref().is_some_and(type_expr_is_normative)
                    || block_uses_normative(&f.body)
                {
                    return true;
                }
            }
            Item::ExternFn(_) | Item::Static(_) | Item::TraitImpl(_) => {}
        }
    }
    false
}

fn type_expr_is_normative(ty: &TypeExpr) -> bool {
    match &ty.kind {
        TypeExprKind::Path(_)
        | TypeExprKind::Generic { .. }
        | TypeExprKind::Tuple(_)
        | TypeExprKind::Slice(_)
        | TypeExprKind::FnPtr { .. } => true,
        TypeExprKind::Named(n) => matches!(n.as_str(), "char" | "str" | "String" | "Vec" | "Map"),
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner)
        | TypeExprKind::Array { elem: inner, .. }
        | TypeExprKind::Simd { elem: inner, .. } => type_expr_is_normative(inner),
        TypeExprKind::Unit | TypeExprKind::Error => false,
    }
}

fn block_uses_normative(block: &Block) -> bool {
    for stmt in &block.stmts {
        if stmt_uses_normative(stmt) {
            return true;
        }
    }
    block
        .tail_expr
        .as_deref()
        .is_some_and(expr_uses_normative)
}

fn stmt_uses_normative(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::LetPat { .. }
        | StmtKind::For { .. }
        | StmtKind::Loop { .. }
        | StmtKind::BreakVal(_) => true,
        StmtKind::Let { ty, init, .. } => {
            ty.as_ref().is_some_and(type_expr_is_normative) || expr_uses_normative(init)
        }
        StmtKind::Assign { target, value } => {
            expr_uses_normative(target) || expr_uses_normative(value)
        }
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) => expr_uses_normative(e),
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            expr_uses_normative(cond)
                || block_uses_normative(then_block)
                || else_block.as_ref().is_some_and(block_uses_normative)
        }
        StmtKind::While { cond, body } => expr_uses_normative(cond) || block_uses_normative(body),
        StmtKind::Scope { body } => block_uses_normative(body),
        StmtKind::Return(None) | StmtKind::Break | StmtKind::Continue | StmtKind::Error => false,
    }
}

fn expr_uses_normative(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::StringInterp { .. }
        | ExprKind::PathExpr(_)
        | ExprKind::Move(_)
        | ExprKind::MutArg(_)
        | ExprKind::MethodCall { .. }
        | ExprKind::PathCall { .. }
        | ExprKind::Tuple(_)
        | ExprKind::TupleIndex { .. }
        | ExprKind::Range { .. }
        | ExprKind::Closure { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfExpr { .. }
        | ExprKind::LoopExpr(_)
        | ExprKind::BlockExpr(_)
        | ExprKind::TryCatch { .. }
        | ExprKind::Provide { .. }
        | ExprKind::TryOp(_)
        | ExprKind::CallExpr { .. }
        | ExprKind::EnumVariant { .. } => true,
        ExprKind::Unary { op, expr } => *op == UnaryOp::BitNot || expr_uses_normative(expr),
        ExprKind::Binary { lhs, rhs, .. } => expr_uses_normative(lhs) || expr_uses_normative(rhs),
        ExprKind::Borrow { expr, .. }
        | ExprKind::Deref(expr)
        | ExprKind::Await(expr)
        | ExprKind::FieldAccess { base: expr, .. }
        | ExprKind::ArrayRepeat { value: expr, .. }
        | ExprKind::Cast { expr, .. } => expr_uses_normative(expr),
        ExprKind::Call { args, .. } | ExprKind::SimdAssociatedCall { args, .. } => {
            args.iter().any(expr_uses_normative)
        }
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, e)| expr_uses_normative(e)),
        ExprKind::ArrayLit(elems) => elems.iter().any(expr_uses_normative),
        ExprKind::Index { base, index } => expr_uses_normative(base) || expr_uses_normative(index),
        ExprKind::UnsafeBlock(b) => block_uses_normative(b),
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::UnitLit
        | ExprKind::Ident(_)
        | ExprKind::Error => false,
    }
}

fn is_builtin_generic_collection(name: &str) -> bool {
    matches!(
        name,
        "Vec" | "Map" | "Set" | "Iter" | "IterMut" | "IntoIter"
    )
}

fn type_expr_needs_module_lowering(ty: &TypeExpr) -> bool {
    match &ty.kind {
        TypeExprKind::Generic { name, args } => {
            if is_builtin_generic_collection(name) {
                args.iter().any(|a| match a {
                    TypeArg::Type(t) => type_expr_needs_module_lowering(t),
                    TypeArg::ConstInt(_) => false,
                })
            } else {
                true
            }
        }
        TypeExprKind::Ref { inner, .. }
        | TypeExprKind::RawPtr { inner, .. }
        | TypeExprKind::Box(inner)
        | TypeExprKind::Slice(inner)
        | TypeExprKind::Array { elem: inner, .. }
        | TypeExprKind::Simd { elem: inner, .. } => type_expr_needs_module_lowering(inner),
        TypeExprKind::Tuple(elems) => elems.iter().any(type_expr_needs_module_lowering),
        TypeExprKind::FnPtr { params, ret, .. } => {
            params.iter().any(type_expr_needs_module_lowering)
                || ret.as_deref().is_some_and(type_expr_needs_module_lowering)
        }
        _ => false,
    }
}

/// Returns `true` if `prog` contains constructs that require per-module AST lowering
/// (`lower_module_with_env`) for semantic checking parity: inline `mod`, generic definitions,
/// or generic type/call/struct/trait/impl instantiations.
///
/// Non-generic `trait`, `impl`, `enum`, `match`, `const`, `type`, `effect`, `fails`, `needs`,
/// `for`, `loop`, and string/char literals are handled directly by the red-green `TypeEnv` pipeline.
fn program_needs_whole_program_lowering(prog: &Program) -> bool {
    for item in &prog.items {
        match item {
            Item::Mod(m) if m.items.is_some() => return true,
            Item::Trait(t) => {
                if !t.generics.is_empty()
                    || t.methods.iter().any(|m| {
                        !m.sig.generics.is_empty()
                            || m.sig
                                .params
                                .iter()
                                .any(|p| type_expr_needs_module_lowering(&p.ty))
                            || m.sig
                                .return_type
                                .as_ref()
                                .is_some_and(type_expr_needs_module_lowering)
                            || m.default_body
                                .as_ref()
                                .is_some_and(block_needs_whole_program_lowering)
                    })
                {
                    return true;
                }
            }
            Item::Impl(imp) => {
                if !imp.generics.is_empty()
                    || type_expr_needs_module_lowering(&imp.target_type)
                    || imp
                        .trait_ref
                        .as_ref()
                        .is_some_and(type_expr_needs_module_lowering)
                    || imp.methods.iter().any(|m| {
                        !m.generics.is_empty()
                            || m.params
                                .iter()
                                .any(|p| type_expr_needs_module_lowering(&p.ty))
                            || m.return_type
                                .as_ref()
                                .is_some_and(type_expr_needs_module_lowering)
                            || block_needs_whole_program_lowering(&m.body)
                    })
                {
                    return true;
                }
            }
            Item::Struct(s) => {
                if !s.generics.is_empty()
                    || s.fields
                        .iter()
                        .any(|f| type_expr_needs_module_lowering(&f.ty))
                    || matches!(&s.kind, StructKind::Tuple(tys) if tys.iter().any(type_expr_needs_module_lowering))
                {
                    return true;
                }
            }
            Item::Enum(e) => {
                if !e.generics.is_empty()
                    || e.variants.iter().any(|v| match &v.kind {
                        VariantKind::Unit => false,
                        VariantKind::Tuple(tys) => tys.iter().any(type_expr_needs_module_lowering),
                        VariantKind::Struct(fs) => {
                            fs.iter().any(|f| type_expr_needs_module_lowering(&f.ty))
                        }
                    })
                {
                    return true;
                }
            }
            Item::TypeAlias(ta) => {
                if !ta.generics.is_empty() || type_expr_needs_module_lowering(&ta.ty) {
                    return true;
                }
            }
            Item::Function(f) => {
                if !f.generics.is_empty()
                    || f.params
                        .iter()
                        .any(|p| type_expr_needs_module_lowering(&p.ty))
                    || f.return_type
                        .as_ref()
                        .is_some_and(type_expr_needs_module_lowering)
                    || block_needs_whole_program_lowering(&f.body)
                {
                    return true;
                }
            }
            Item::Static(st) => {
                if type_expr_needs_module_lowering(&st.ty)
                    || expr_needs_whole_program_lowering(&st.init)
                {
                    return true;
                }
            }
            Item::Const(c)
                if type_expr_needs_module_lowering(&c.ty)
                    || expr_needs_whole_program_lowering(&c.init) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn block_needs_whole_program_lowering(block: &Block) -> bool {
    for stmt in &block.stmts {
        if stmt_needs_whole_program_lowering(stmt) {
            return true;
        }
    }
    block
        .tail_expr
        .as_deref()
        .is_some_and(expr_needs_whole_program_lowering)
}

fn stmt_needs_whole_program_lowering(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Let { ty, init, .. } | StmtKind::LetPat { ty, init, .. } => {
            ty.as_ref().is_some_and(type_expr_needs_module_lowering)
                || expr_needs_whole_program_lowering(init)
        }
        StmtKind::Assign { target, value } => {
            expr_needs_whole_program_lowering(target) || expr_needs_whole_program_lowering(value)
        }
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => {
            expr_needs_whole_program_lowering(e)
        }
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            expr_needs_whole_program_lowering(cond)
                || block_needs_whole_program_lowering(then_block)
                || else_block
                    .as_ref()
                    .is_some_and(block_needs_whole_program_lowering)
        }
        StmtKind::While { cond, body } => {
            expr_needs_whole_program_lowering(cond) || block_needs_whole_program_lowering(body)
        }
        StmtKind::For { iter, body, .. } => {
            expr_needs_whole_program_lowering(iter) || block_needs_whole_program_lowering(body)
        }
        StmtKind::Loop { body } | StmtKind::Scope { body } => {
            block_needs_whole_program_lowering(body)
        }
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::BreakVal(None)
        | StmtKind::Continue
        | StmtKind::Error => false,
    }
}

fn expr_needs_whole_program_lowering(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Call {
            type_args, args, ..
        } => !type_args.is_empty() || args.iter().any(expr_needs_whole_program_lowering),
        ExprKind::StructLit {
            type_args, fields, ..
        } => {
            !type_args.is_empty()
                || fields
                    .iter()
                    .any(|(_, e)| expr_needs_whole_program_lowering(e))
        }
        ExprKind::PathCall { .. } | ExprKind::Closure { .. } => true,
        ExprKind::CallExpr { callee, args } => {
            expr_needs_whole_program_lowering(callee)
                || args.iter().any(expr_needs_whole_program_lowering)
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_needs_whole_program_lowering(receiver)
                || args.iter().any(expr_needs_whole_program_lowering)
        }
        ExprKind::SimdAssociatedCall { args, .. } | ExprKind::ArrayLit(args) | ExprKind::Tuple(args) => {
            args.iter().any(expr_needs_whole_program_lowering)
        }
        ExprKind::StringInterp { exprs, .. } => {
            exprs.iter().any(expr_needs_whole_program_lowering)
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => false,
            EnumVariantInit::Tuple(es) => es.iter().any(expr_needs_whole_program_lowering),
            EnumVariantInit::Struct(fs) => {
                fs.iter().any(|(_, e)| expr_needs_whole_program_lowering(e))
            }
        },
        ExprKind::Unary { expr: e, .. }
        | ExprKind::Borrow { expr: e, .. }
        | ExprKind::Move(e)
        | ExprKind::MutArg(e)
        | ExprKind::Deref(e)
        | ExprKind::FieldAccess { base: e, .. }
        | ExprKind::TupleIndex { base: e, .. }
        | ExprKind::ArrayRepeat { value: e, .. }
        | ExprKind::Cast { expr: e, .. }
        | ExprKind::TryOp(e)
        | ExprKind::Await(e) => expr_needs_whole_program_lowering(e),
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | ExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => expr_needs_whole_program_lowering(lhs) || expr_needs_whole_program_lowering(rhs),
        ExprKind::Match { scrutinee, arms } => {
            expr_needs_whole_program_lowering(scrutinee)
                || arms.iter().any(|a| {
                    a.guard
                        .as_ref()
                        .is_some_and(expr_needs_whole_program_lowering)
                        || expr_needs_whole_program_lowering(&a.body)
                })
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            expr_needs_whole_program_lowering(cond)
                || block_needs_whole_program_lowering(then_block)
                || else_branch
                    .as_deref()
                    .is_some_and(expr_needs_whole_program_lowering)
        }
        ExprKind::LoopExpr(b) | ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
            block_needs_whole_program_lowering(b)
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            block_needs_whole_program_lowering(try_block)
                || block_needs_whole_program_lowering(catch_block)
        }
        ExprKind::Provide { bindings, body } => {
            bindings
                .iter()
                .any(|(_, e)| expr_needs_whole_program_lowering(e))
                || block_needs_whole_program_lowering(body)
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Ident(_)
        | ExprKind::PathExpr(_)
        | ExprKind::Error => false,
    }
}

fn validate_ichor_extension(path: &Path) -> Result<(), String> {
    let ok = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e == SOURCE_EXTENSION)
        .unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid source file `{}`: Ichor source files must use the `.{}` extension",
            path.display(),
            SOURCE_EXTENSION
        ))
    }
}

fn canonical_path_str(path: &Path) -> (PathBuf, String) {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canon.display().to_string();
    (canon, s)
}

fn cached_fn_sig_from_def(f: &FnDef) -> CachedFnSig {
    CachedFnSig {
        attrs: f.attrs.clone(),
        visibility: f.visibility,
        is_unsafe: f.is_unsafe,
        is_async: f.is_async,
        is_const: f.is_const,
        name: f.name.clone(),
        generics: f.generics.clone(),
        params: f.params.clone(),
        return_type: f.return_type.clone(),
        fails: f.fails.clone(),
        needs: f.needs.clone(),
        where_bounds: f.where_bounds.clone(),
        span: f.span,
    }
}

fn record_callee_runtime_hints(callee: &str, summary: &mut CachedCapabilitySummary) {
    if callee.starts_with("sys_") {
        summary.uses_sys_intrinsics = true;
        summary.uses_rt_bridge = true;
    } else if callee.starts_with("sync_") || callee.starts_with("task_rt_") {
        summary.uses_sync_intrinsics = true;
    } else if callee.starts_with("mem_") {
        summary.uses_mem_intrinsics = true;
        summary.uses_rt_bridge = true;
    } else if callee.starts_with("eco_") {
        summary.uses_eco_intrinsics = true;
    } else if callee.starts_with("ichor_rt_") {
        summary.uses_rt_bridge = true;
    }
}

fn collect_cap_summary_in_expr(
    expr: &Expr,
    summary: &mut CachedCapabilitySummary,
    fn_callees: &mut Option<&mut Vec<String>>,
) {
    match &expr.kind {
        ExprKind::UnsafeBlock(block) => {
            summary
                .unsafe_uses
                .push(("use an `unsafe` block".to_string(), expr.span));
            collect_cap_summary_in_block(block, summary, fn_callees);
        }
        ExprKind::Call { callee, args, .. } => {
            summary.call_sites.push((callee.clone(), expr.span));
            record_callee_runtime_hints(callee, summary);
            if let Some(callees) = fn_callees.as_deref_mut() {
                callees.push(callee.clone());
            }
            for a in args {
                collect_cap_summary_in_expr(a, summary, fn_callees);
            }
        }
        ExprKind::CallExpr { callee, args } => {
            collect_cap_summary_in_expr(callee, summary, fn_callees);
            for a in args {
                collect_cap_summary_in_expr(a, summary, fn_callees);
            }
        }
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => {}
            EnumVariantInit::Tuple(es) => {
                for e in es {
                    collect_cap_summary_in_expr(e, summary, fn_callees);
                }
            }
            EnumVariantInit::Struct(fs) => {
                for (_, v) in fs {
                    collect_cap_summary_in_expr(v, summary, fn_callees);
                }
            }
        },
        ExprKind::Binary { lhs, rhs, .. }
        | ExprKind::Index {
            base: lhs,
            index: rhs,
        }
        | ExprKind::Range {
            start: lhs,
            end: rhs,
            ..
        } => {
            collect_cap_summary_in_expr(lhs, summary, fn_callees);
            collect_cap_summary_in_expr(rhs, summary, fn_callees);
        }
        ExprKind::Cast { expr: inner, ty } => {
            if matches!(ty.kind, TypeExprKind::RawPtr { .. }) {
                summary
                    .unsafe_uses
                    .push(("cast to a raw pointer type".to_string(), expr.span));
            }
            collect_cap_summary_in_expr(inner, summary, fn_callees);
        }
        ExprKind::Unary { expr: inner, .. }
        | ExprKind::Borrow { expr: inner, .. }
        | ExprKind::Deref(inner)
        | ExprKind::FieldAccess { base: inner, .. }
        | ExprKind::ArrayRepeat { value: inner, .. }
        | ExprKind::Await(inner)
        | ExprKind::Move(inner)
        | ExprKind::MutArg(inner)
        | ExprKind::TryOp(inner)
        | ExprKind::TupleIndex { base: inner, .. }
        | ExprKind::Closure { body: inner, .. } => {
            collect_cap_summary_in_expr(inner, summary, fn_callees);
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                collect_cap_summary_in_expr(v, summary, fn_callees);
            }
        }
        ExprKind::ArrayLit(elems)
        | ExprKind::SimdAssociatedCall { args: elems, .. }
        | ExprKind::StringInterp { exprs: elems, .. }
        | ExprKind::Tuple(elems)
        | ExprKind::PathCall { args: elems, .. } => {
            for e in elems {
                collect_cap_summary_in_expr(e, summary, fn_callees);
            }
        }
        ExprKind::MethodCall { receiver, args, .. } => {
            collect_cap_summary_in_expr(receiver, summary, fn_callees);
            for a in args {
                collect_cap_summary_in_expr(a, summary, fn_callees);
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            collect_cap_summary_in_expr(scrutinee, summary, fn_callees);
            for arm in arms {
                if let Some(g) = &arm.guard {
                    collect_cap_summary_in_expr(g, summary, fn_callees);
                }
                collect_cap_summary_in_expr(&arm.body, summary, fn_callees);
            }
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            collect_cap_summary_in_expr(cond, summary, fn_callees);
            collect_cap_summary_in_block(then_block, summary, fn_callees);
            if let Some(eb) = else_branch {
                collect_cap_summary_in_expr(eb, summary, fn_callees);
            }
        }
        ExprKind::LoopExpr(block) | ExprKind::BlockExpr(block) => {
            collect_cap_summary_in_block(block, summary, fn_callees);
        }
        ExprKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_cap_summary_in_block(try_block, summary, fn_callees);
            collect_cap_summary_in_block(catch_block, summary, fn_callees);
        }
        ExprKind::Provide { bindings, body } => {
            for (_, e) in bindings {
                collect_cap_summary_in_expr(e, summary, fn_callees);
            }
            collect_cap_summary_in_block(body, summary, fn_callees);
        }
        ExprKind::IntLit(_)
        | ExprKind::FloatLit(_)
        | ExprKind::BoolLit(_)
        | ExprKind::CharLit(_)
        | ExprKind::StringLit(_)
        | ExprKind::UnitLit
        | ExprKind::Ident(_)
        | ExprKind::PathExpr(_)
        | ExprKind::Error => {}
    }
}

fn collect_cap_summary_in_stmt(
    stmt: &Stmt,
    summary: &mut CachedCapabilitySummary,
    fn_callees: &mut Option<&mut Vec<String>>,
) {
    match &stmt.kind {
        StmtKind::Let { init, .. } | StmtKind::LetPat { init, .. } => {
            collect_cap_summary_in_expr(init, summary, fn_callees);
        }
        StmtKind::Assign { target, value } => {
            collect_cap_summary_in_expr(target, summary, fn_callees);
            collect_cap_summary_in_expr(value, summary, fn_callees);
        }
        StmtKind::Return(Some(e)) | StmtKind::Expr(e) | StmtKind::BreakVal(Some(e)) => {
            collect_cap_summary_in_expr(e, summary, fn_callees);
        }
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::BreakVal(None)
        | StmtKind::Continue
        | StmtKind::Error => {}
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            collect_cap_summary_in_expr(cond, summary, fn_callees);
            collect_cap_summary_in_block(then_block, summary, fn_callees);
            if let Some(eb) = else_block {
                collect_cap_summary_in_block(eb, summary, fn_callees);
            }
        }
        StmtKind::While { cond, body } => {
            collect_cap_summary_in_expr(cond, summary, fn_callees);
            collect_cap_summary_in_block(body, summary, fn_callees);
        }
        StmtKind::For { iter, body, .. } => {
            collect_cap_summary_in_expr(iter, summary, fn_callees);
            collect_cap_summary_in_block(body, summary, fn_callees);
        }
        StmtKind::Loop { body } | StmtKind::Scope { body } => {
            collect_cap_summary_in_block(body, summary, fn_callees);
        }
    }
}

fn collect_cap_summary_in_block(
    block: &Block,
    summary: &mut CachedCapabilitySummary,
    fn_callees: &mut Option<&mut Vec<String>>,
) {
    for stmt in &block.stmts {
        collect_cap_summary_in_stmt(stmt, summary, fn_callees);
    }
    if let Some(tail) = &block.tail_expr {
        collect_cap_summary_in_expr(tail, summary, fn_callees);
    }
}

fn collect_cap_summary_in_item(item: &Item, summary: &mut CachedCapabilitySummary) {
    match item {
        Item::Function(f) => {
            if f.is_unsafe {
                // SAFETY-REVIEW: capability summary metadata string enforcing E0501 unsafe gate
                summary
                    .unsafe_uses
                    .push((format!("declare `unsafe fn {}`", f.name), f.span));
            }
            let mut callees = Vec::new();
            collect_cap_summary_in_block(&f.body, summary, &mut Some(&mut callees));
            if !callees.is_empty() {
                summary.fn_call_edges.push((f.name.clone(), callees));
            }
        }
        Item::ExternFn(ef) => {
            if ef.name.starts_with("ichor_rt_") {
                summary.uses_rt_bridge = true;
            }
        }
        Item::Static(st) => {
            if st.mutable {
                summary
                    .unsafe_uses
                    .push((format!("declare `static mut {}`", st.name), st.span));
            }
            collect_cap_summary_in_expr(&st.init, summary, &mut None);
        }
        Item::TraitImpl(ti) => {
            if ti.is_unsafe {
                summary.unsafe_uses.push((
                    format!("declare `unsafe impl {} for {}`", ti.trait_kind, ti.target_type),
                    ti.span,
                ));
            }
        }
        Item::Const(c) => {
            collect_cap_summary_in_expr(&c.init, summary, &mut None);
        }
        Item::Mod(m) => {
            if let Some(items) = &m.items {
                for sub in items {
                    collect_cap_summary_in_item(sub, summary);
                }
            }
        }
        Item::Impl(imp) => {
            for m in &imp.methods {
                if m.is_unsafe {
                    // SAFETY-REVIEW: capability summary metadata string enforcing E0501 unsafe gate
                    summary
                        .unsafe_uses
                        .push((format!("declare `unsafe fn {}`", m.name), m.span));
                }
                collect_cap_summary_in_block(&m.body, summary, &mut None);
            }
        }
        Item::Struct(_)
        | Item::Import(_)
        | Item::Enum(_)
        | Item::TypeAlias(_)
        | Item::Trait(_)
        | Item::Effect(_) => {}
    }
}

fn extract_capability_summary(prog: &Program) -> CachedCapabilitySummary {
    let mut summary = CachedCapabilitySummary::default();
    for item in &prog.items {
        collect_cap_summary_in_item(item, &mut summary);
    }
    summary
}

const IMPL_METHOD_KEY_PREFIX: &str = "__impl#";

fn encode_impl_method_key(impl_idx: usize, method_name: &str) -> String {
    format!("{}{}::{}", IMPL_METHOD_KEY_PREFIX, impl_idx, method_name)
}

fn find_impl_method_by_key<'a>(prog: &'a Program, key: &str) -> Option<(&'a ImplDef, &'a FnDef)> {
    let rest = key.strip_prefix(IMPL_METHOD_KEY_PREFIX)?;
    let (idx_str, method_name) = rest.split_once("::")?;
    let target_idx: usize = idx_str.parse().ok()?;
    let mut impl_idx = 0usize;
    for item in &prog.items {
        if let Item::Impl(imp) = item {
            if impl_idx == target_idx {
                let method = imp.methods.iter().find(|m| m.name == method_name)?;
                return Some((imp, method));
            }
            impl_idx += 1;
        }
    }
    None
}

fn slice_item_source(source: Option<&str>, span: Span) -> Option<String> {
    let src = source?;
    if span.start <= span.end
        && span.end <= src.len()
        && src.is_char_boundary(span.start)
        && src.is_char_boundary(span.end)
    {
        Some(src[span.start..span.end].to_string())
    } else {
        None
    }
}

fn program_has_template_bodies(prog: &Program) -> bool {
    fn items_have_templates(items: &[Item]) -> bool {
        for item in items {
            match item {
                Item::Function(f) if !f.generics.is_empty() => return true,
                Item::Impl(imp) if !imp.generics.is_empty() => return true,
                Item::Trait(t) if t.methods.iter().any(|m| m.default_body.is_some()) => return true,
                Item::Mod(m) => {
                    if let Some(sub) = &m.items {
                        if items_have_templates(sub) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        false
    }
    items_have_templates(&prog.items)
}

#[allow(clippy::too_many_arguments)]
fn extract_items_into_signature(
    items: &[Item],
    source: Option<&str>,
    sig: &mut CachedModuleSignature,
    fn_names: &mut Vec<String>,
    has_statics: &mut bool,
    impl_idx: &mut usize,
    tmpl_hasher: &mut Hasher128,
    has_templates: &mut bool,
) {
    for item in items {
        match item {
            Item::Struct(s) => sig.structs.push(s.clone()),
            Item::Enum(e) => sig.enums.push(e.clone()),
            Item::TypeAlias(ta) => sig.type_aliases.push(ta.clone()),
            Item::Trait(t) => {
                let mut any_default = false;
                for m in &t.methods {
                    if let Some(def_body) = &m.default_body {
                        any_default = true;
                        let dummy = FnDef {
                            visibility: Visibility::Pub,
                            attrs: m.sig.attrs.clone(),
                            is_unsafe: m.sig.is_unsafe,
                            is_async: m.sig.is_async,
                            is_const: m.sig.is_const,
                            name: m.sig.name.clone(),
                            generics: m.sig.generics.clone(),
                            params: m.sig.params.clone(),
                            return_type: m.sig.return_type.clone(),
                            fails: m.sig.fails.clone(),
                            needs: m.sig.needs.clone(),
                            where_bounds: m.sig.where_bounds.clone(),
                            body: def_body.clone(),
                            span: m.span,
                        };
                        tmpl_hasher.write_str(&t.name);
                        tmpl_hasher.write_str(&m.sig.name);
                        tmpl_hasher.write_fingerprint(fingerprint_fn_body(&dummy));
                    }
                }
                if any_default {
                    *has_templates = true;
                    if let Some(snippet) = slice_item_source(source, t.span) {
                        sig.generic_template_sources.push(snippet);
                    }
                }
                sig.traits.push(CachedTraitSig {
                    name: t.name.clone(),
                    generics: t.generics.clone(),
                    supertraits: t.supertraits.clone(),
                    assoc_types: t.assoc_types.clone(),
                    methods: t
                        .methods
                        .iter()
                        .map(|m| CachedTraitMethodSig {
                            sig: m.sig.clone(),
                            has_default_body: m.default_body.is_some(),
                            span: m.span,
                        })
                        .collect(),
                    span: t.span,
                });
            }
            Item::Impl(imp) => {
                if !imp.generics.is_empty() {
                    *has_templates = true;
                    for m in &imp.methods {
                        tmpl_hasher.write_str(&m.name);
                        tmpl_hasher.write_fingerprint(fingerprint_fn_body(m));
                    }
                    if let Some(snippet) = slice_item_source(source, imp.span) {
                        sig.generic_template_sources.push(snippet);
                    }
                } else {
                    for m in &imp.methods {
                        fn_names.push(encode_impl_method_key(*impl_idx, &m.name));
                    }
                }
                *impl_idx += 1;
                sig.impls.push(CachedImplSig {
                    is_unsafe: imp.is_unsafe,
                    generics: imp.generics.clone(),
                    trait_ref: imp.trait_ref.clone(),
                    target_type: imp.target_type.clone(),
                    assoc_types: imp.assoc_types.clone(),
                    methods: imp.methods.iter().map(cached_fn_sig_from_def).collect(),
                    span: imp.span,
                });
            }
            Item::Effect(ef) => sig.effects.push(ef.clone()),
            Item::Const(c) => {
                *has_statics = true;
                sig.consts.push(CachedConstSig {
                    name: c.name.clone(),
                    ty: c.ty.clone(),
                    init_fingerprint: fingerprint_const_init(c),
                    span: c.span,
                });
            }
            Item::Function(f) => {
                if !f.generics.is_empty() {
                    *has_templates = true;
                    tmpl_hasher.write_str(&f.name);
                    tmpl_hasher.write_fingerprint(fingerprint_fn_body(f));
                    if let Some(snippet) = slice_item_source(source, f.span) {
                        sig.generic_template_sources.push(snippet);
                    }
                } else {
                    fn_names.push(f.name.clone());
                }
                sig.fn_sigs.push(cached_fn_sig_from_def(f));
            }
            Item::ExternFn(ef) => sig.extern_fns.push(ef.clone()),
            Item::Static(st) => {
                *has_statics = true;
                sig.statics.push(CachedStaticSig {
                    name: st.name.clone(),
                    mutable: st.mutable,
                    ty: st.ty.clone(),
                    span: st.span,
                });
            }
            Item::TraitImpl(ti) => sig.trait_impls.push(ti.clone()),
            Item::Mod(m) => {
                if let Some(sub) = &m.items {
                    extract_items_into_signature(
                        sub,
                        source,
                        sig,
                        fn_names,
                        has_statics,
                        impl_idx,
                        tmpl_hasher,
                        has_templates,
                    );
                }
            }
            Item::Import(_) => {}
        }
    }
}

fn extract_module_signature(
    prog: &Program,
    source: Option<&str>,
) -> (CachedModuleSignature, Vec<String>, bool) {
    let mut sig = CachedModuleSignature {
        uses_normative: program_uses_normative_features(prog),
        needs_lowering: program_needs_whole_program_lowering(prog),
        cap_summary: extract_capability_summary(prog),
        ..CachedModuleSignature::default()
    };
    let mut fn_names = Vec::new();
    let mut has_statics = false;
    let mut impl_idx = 0usize;
    let mut tmpl_hasher = Hasher128::new();
    let mut has_templates = false;

    extract_items_into_signature(
        &prog.items,
        source,
        &mut sig,
        &mut fn_names,
        &mut has_statics,
        &mut impl_idx,
        &mut tmpl_hasher,
        &mut has_templates,
    );

    if has_templates {
        sig.generic_template_fingerprint = tmpl_hasher.finish();
    }

    (sig, fn_names, has_statics)
}

fn hash_cached_fn_sig(h: &mut Hasher128, f: &CachedFnSig) {
    let dummy_fn = FnDef {
        visibility: f.visibility,
        attrs: f.attrs.clone(),
        is_const: f.is_const,
        is_unsafe: f.is_unsafe,
        is_async: f.is_async,
        name: f.name.clone(),
        generics: f.generics.clone(),
        params: f.params.clone(),
        return_type: f.return_type.clone(),
        fails: f.fails.clone(),
        needs: f.needs.clone(),
        where_bounds: f.where_bounds.clone(),
        body: Block {
            stmts: Vec::new(),
            tail_expr: None,
            span: Span::dummy(),
        },
        span: Span::dummy(),
    };
    hash_fn_sig_semantic(h, &dummy_fn);
}

fn fingerprint_module_signature(sig: &CachedModuleSignature) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_bool(sig.uses_normative);
    h.write_bool(sig.needs_lowering);

    h.write_usize(sig.structs.len());
    for s in &sig.structs {
        hash_struct_def_semantic(&mut h, s);
    }

    h.write_usize(sig.enums.len());
    for e in &sig.enums {
        hash_enum_def_semantic(&mut h, e);
    }

    h.write_usize(sig.type_aliases.len());
    for ta in &sig.type_aliases {
        hash_type_alias_semantic(&mut h, ta);
    }

    h.write_usize(sig.traits.len());
    for t in &sig.traits {
        h.write_u8(0x20);
        h.write_str(&t.name);
        h.write_usize(t.generics.len());
        for g in &t.generics {
            hash_generic_param(&mut h, g);
        }
        h.write_usize(t.supertraits.len());
        for st in &t.supertraits {
            h.write_usize(st.len());
            for seg in st {
                h.write_str(seg);
            }
        }
        h.write_usize(t.assoc_types.len());
        for at in &t.assoc_types {
            h.write_str(at);
        }
        h.write_usize(t.methods.len());
        for m in &t.methods {
            hash_fn_sig_def_semantic(&mut h, &m.sig);
            h.write_bool(m.has_default_body);
        }
    }

    h.write_usize(sig.impls.len());
    for imp in &sig.impls {
        h.write_u8(0x21);
        h.write_bool(imp.is_unsafe);
        h.write_usize(imp.generics.len());
        for g in &imp.generics {
            hash_generic_param(&mut h, g);
        }
        match &imp.trait_ref {
            Some(tr) => {
                h.write_u8(1);
                hash_type_expr(&mut h, tr);
            }
            None => h.write_u8(0),
        }
        hash_type_expr(&mut h, &imp.target_type);
        h.write_usize(imp.assoc_types.len());
        for ta in &imp.assoc_types {
            hash_type_alias_semantic(&mut h, ta);
        }
        h.write_usize(imp.methods.len());
        for m in &imp.methods {
            hash_cached_fn_sig(&mut h, m);
        }
    }

    h.write_usize(sig.effects.len());
    for ef in &sig.effects {
        hash_effect_def_semantic(&mut h, ef);
    }

    h.write_usize(sig.consts.len());
    for c in &sig.consts {
        h.write_u8(0x22);
        h.write_str(&c.name);
        hash_type_expr(&mut h, &c.ty);
        h.write_fingerprint(c.init_fingerprint);
    }

    h.write_usize(sig.fn_sigs.len());
    for f in &sig.fn_sigs {
        hash_cached_fn_sig(&mut h, f);
    }
    h.write_usize(sig.extern_fns.len());
    for ef in &sig.extern_fns {
        hash_extern_fn_semantic(&mut h, ef);
    }
    h.write_usize(sig.statics.len());
    for st in &sig.statics {
        let dummy_st = StaticDef {
            visibility: Visibility::Private,
            name: st.name.clone(),
            mutable: st.mutable,
            ty: st.ty.clone(),
            init: Expr {
                module_id: ModuleId::ROOT,
                id: LocalExprId(0),
                kind: ExprKind::UnitLit,
                span: Span::dummy(),
            },
            span: Span::dummy(),
        };
        hash_static_sig_semantic(&mut h, &dummy_st);
    }
    h.write_usize(sig.trait_impls.len());
    for ti in &sig.trait_impls {
        hash_trait_impl_semantic(&mut h, ti);
    }
    h.write_fingerprint(sig.generic_template_fingerprint);
    h.finish()
}

/// Complete resolved cross-module symbol table, normative `TypeEnv`, and borrowck parameter modes.
#[derive(Debug, Clone)]
pub struct ResolvedSymbols {
    pub typed: TypedProgram,
    pub env: TypeEnv,
    pub param_modes: HashMap<String, Vec<ParamMode>>,
}

fn hash_fn_sig_resolved(h: &mut Hasher128, f: &FnSig) {
    h.write_str(&f.name);
    h.write_bool(f.is_unsafe);
    h.write_bool(f.is_extern);
    h.write_bool(f.is_async);
    h.write_bool(f.fast_math);
    h.write_usize(f.params.len());
    for (pname, pmut, pty) in &f.params {
        h.write_str(pname);
        h.write_bool(*pmut);
        h.write_str(&pty.to_string());
    }
    h.write_str(&f.return_type.to_string());
}

fn fingerprint_resolved_symbols(resolved: &ResolvedSymbols, diags: &[Diagnostic]) -> Fingerprint {
    let typed = &resolved.typed;
    let env = &resolved.env;
    let mut h = Hasher128::new();
    let mut struct_names: Vec<&String> = typed.structs.keys().collect();
    struct_names.sort();
    h.write_usize(struct_names.len());
    for name in struct_names {
        let s = &typed.structs[name];
        h.write_str(&s.name);
        h.write_usize(s.fields.len());
        for (fname, fty) in &s.fields {
            h.write_str(fname);
            h.write_str(&fty.to_string());
        }
    }

    let mut fn_names: Vec<&String> = typed.functions.keys().collect();
    fn_names.sort();
    h.write_usize(fn_names.len());
    for name in fn_names {
        hash_fn_sig_resolved(&mut h, &typed.functions[name]);
    }

    let mut static_names: Vec<&String> = typed.statics.keys().collect();
    static_names.sort();
    h.write_usize(static_names.len());
    for name in static_names {
        let st = &typed.statics[name];
        h.write_str(&st.name);
        h.write_bool(st.mutable);
        h.write_str(&st.ty.to_string());
    }

    let mut impl_keys: Vec<&(String, MarkerTrait)> = typed.trait_impls.keys().collect();
    impl_keys.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| (a.1 as u8).cmp(&(b.1 as u8))));
    h.write_usize(impl_keys.len());
    for k in impl_keys {
        let info = &typed.trait_impls[k];
        h.write_str(&k.0);
        h.write_u8(k.1 as u8);
        h.write_bool(info.is_unsafe);
        h.write_bool(info.is_negative);
    }

    // Hash TypeEnv fields deterministically
    let mut enum_names: Vec<&String> = env.enums.keys().collect();
    enum_names.sort();
    h.write_usize(enum_names.len());
    for name in enum_names {
        let e = &env.enums[name];
        h.write_str(&e.name);
        h.write_usize(e.generics.len());
        for g in &e.generics {
            h.write_str(g);
        }
        h.write_usize(e.variants.len());
        for v in &e.variants {
            h.write_str(&v.name);
            h.write_i64(v.tag);
            h.write_bool(v.is_struct);
            h.write_bool(v.is_tuple);
            h.write_usize(v.fields.len());
            for (fnm, fty) in &v.fields {
                h.write_str(fnm);
                h.write_str(&fty.to_string());
            }
        }
    }

    let mut alias_names: Vec<&String> = env.type_aliases.keys().collect();
    alias_names.sort();
    h.write_usize(alias_names.len());
    for name in alias_names {
        h.write_str(name);
        h.write_str(&env.type_aliases[name].to_string());
    }

    let mut trait_names: Vec<&String> = env.traits.keys().collect();
    trait_names.sort();
    h.write_usize(trait_names.len());
    for name in trait_names {
        let t = &env.traits[name];
        h.write_str(&t.name);
        h.write_usize(t.assoc_types.len());
        for at in &t.assoc_types {
            h.write_str(at);
        }
        h.write_usize(t.methods.len());
        for m in &t.methods {
            hash_fn_sig_def_semantic(&mut h, &m.sig);
            h.write_bool(m.default_body.is_some());
        }
    }

    let mut method_keys: Vec<&(String, String)> = env.impl_methods.keys().collect();
    method_keys.sort();
    h.write_usize(method_keys.len());
    for k in method_keys {
        h.write_str(&k.0);
        h.write_str(&k.1);
        hash_fn_sig_resolved(&mut h, &env.impl_methods[k]);
    }

    let mut effect_names: Vec<&String> = env.effects.keys().collect();
    effect_names.sort();
    h.write_usize(effect_names.len());
    for name in effect_names {
        let ef = &env.effects[name];
        h.write_str(&ef.name);
        let mut op_names: Vec<&String> = ef.operations.keys().collect();
        op_names.sort();
        h.write_usize(op_names.len());
        for opn in op_names {
            hash_fn_sig_resolved(&mut h, &ef.operations[opn]);
        }
    }

    let mut sg_names: Vec<&String> = env.struct_generics.keys().collect();
    sg_names.sort();
    h.write_usize(sg_names.len());
    for name in sg_names {
        h.write_str(name);
        let gs = &env.struct_generics[name];
        h.write_usize(gs.len());
        for g in gs {
            h.write_str(g);
        }
    }

    let mut st_names: Vec<&String> = env.struct_is_tuple.keys().collect();
    st_names.sort();
    h.write_usize(st_names.len());
    for name in st_names {
        h.write_str(name);
        h.write_bool(env.struct_is_tuple[name]);
    }

    let mut fg_names: Vec<&String> = env.fn_generics.keys().collect();
    fg_names.sort();
    h.write_usize(fg_names.len());
    for name in fg_names {
        h.write_str(name);
        let gs = &env.fn_generics[name];
        h.write_usize(gs.len());
        for g in gs {
            h.write_str(g);
        }
    }

    let mut ff_names: Vec<&String> = env.fn_fails.keys().collect();
    ff_names.sort();
    h.write_usize(ff_names.len());
    for name in ff_names {
        h.write_str(name);
        let fs = &env.fn_fails[name];
        h.write_usize(fs.len());
        for ft in fs {
            h.write_str(&ft.to_string());
        }
    }

    let mut fn_need_names: Vec<&String> = env.fn_needs.keys().collect();
    fn_need_names.sort();
    h.write_usize(fn_need_names.len());
    for name in fn_need_names {
        h.write_str(name);
        let ns = &env.fn_needs[name];
        h.write_usize(ns.len());
        for n in ns {
            h.write_str(n);
        }
    }

    // Hash borrowck parameter modes
    let mut pm_names: Vec<&String> = resolved.param_modes.keys().collect();
    pm_names.sort();
    h.write_usize(pm_names.len());
    for name in pm_names {
        h.write_str(name);
        let modes = &resolved.param_modes[name];
        h.write_usize(modes.len());
        for m in modes {
            h.write_u8(match m {
                ParamMode::Borrow => 0,
                ParamMode::Mut => 1,
                ParamMode::Move => 2,
            });
        }
    }

    h.write_fingerprint(fingerprint_diagnostics(diags));
    h.finish()
}

fn extract_type_expr_name(ty: &TypeExpr) -> Option<String> {
    match &ty.kind {
        TypeExprKind::Named(n) => Some(n.clone()),
        TypeExprKind::Generic { name, .. } => Some(name.clone()),
        TypeExprKind::Path(segs) => segs.last().cloned(),
        _ => None,
    }
}

/// Resolves all module signatures in deterministic `topo_order` into a `ResolvedSymbols` bundle
/// (`TypedProgram` skeleton + `TypeEnv` + borrowck parameter modes) and returns any resolution/cycle diagnostics.
fn resolve_symbols_from_signatures(
    topo_order: &[ModuleId],
    module_paths: &HashMap<ModuleId, String>,
    signatures: &HashMap<ModuleId, CachedModuleSignature>,
) -> (ResolvedSymbols, Vec<Diagnostic>) {
    let mut structs: HashMap<String, StructInfo> = HashMap::new();
    let mut struct_files: HashMap<String, String> = HashMap::new();
    let mut functions: HashMap<String, FnSig> = HashMap::new();
    let mut statics: HashMap<String, StaticInfo> = HashMap::new();
    let mut trait_impls: HashMap<(String, MarkerTrait), TraitImplInfo> = HashMap::new();
    let mut env = TypeEnv::default();
    let mut param_modes: HashMap<String, Vec<ParamMode>> = HashMap::new();
    let mut errors: Vec<Diagnostic> = Vec::new();

    // Pass 1a: register struct, enum, trait, and effect names
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };
        for s in &sig.structs {
            if structs.contains_key(&s.name) {
                errors.push(
                    Diagnostic::error(
                        "E0200",
                        format!("duplicate struct definition `{}`", s.name),
                        s.span,
                    )
                    .with_file(file.clone()),
                );
            } else {
                struct_files.insert(s.name.clone(), file.clone());
                structs.insert(
                    s.name.clone(),
                    StructInfo {
                        name: s.name.clone(),
                        attrs: s.attrs.clone(),
                        fields: Vec::new(),
                        field_spans: HashMap::new(),
                        span: s.span,
                    },
                );
                if !s.generics.is_empty() {
                    env.struct_generics.insert(
                        s.name.clone(),
                        s.generics.iter().map(|g| g.name().to_string()).collect(),
                    );
                }
                if matches!(s.kind, StructKind::Tuple(_)) {
                    env.struct_is_tuple.insert(s.name.clone(), true);
                }
            }
        }
        for e in &sig.enums {
            if !env.enums.contains_key(&e.name) {
                env.enums.insert(
                    e.name.clone(),
                    EnumInfo {
                        name: e.name.clone(),
                        generics: e.generics.iter().map(|g| g.name().to_string()).collect(),
                        variants: Vec::new(),
                        span: e.span,
                    },
                );
            }
        }
        for t in &sig.traits {
            let tdef = TraitDef {
                visibility: Visibility::Private,
                name: t.name.clone(),
                generics: t.generics.clone(),
                supertraits: t.supertraits.clone(),
                assoc_types: t.assoc_types.clone(),
                methods: t
                    .methods
                    .iter()
                    .map(|m| TraitMethod {
                        sig: m.sig.clone(),
                        default_body: if m.has_default_body {
                            Some(Block {
                                stmts: Vec::new(),
                                tail_expr: None,
                                span: m.span,
                            })
                        } else {
                            None
                        },
                        span: m.span,
                    })
                    .collect(),
                span: t.span,
            };
            env.traits.insert(t.name.clone(), tdef);
        }
        for ef in &sig.effects {
            env.effects.insert(
                ef.name.clone(),
                EffectInfo {
                    name: ef.name.clone(),
                    generics: ef.generics.iter().map(|g| g.name().to_string()).collect(),
                    operations: HashMap::new(),
                    span: ef.span,
                },
            );
        }
    }

    // Pass 1a.5: resolve type aliases
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };
        for ta in &sig.type_aliases {
            let tparams: Vec<String> = ta.generics.iter().map(|g| g.name().to_string()).collect();
            match ichor_typeck::resolve_type_expr_in_ctx(&ta.ty, &structs, &env, &tparams, None, None)
            {
                Ok(ty) => {
                    env.type_aliases.insert(ta.name.clone(), ty);
                }
                Err(e) => errors.push(e.with_file(file.clone())),
            }
        }
    }

    // Pass 1b: resolve struct field types, enum variant types, and effect operations
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };
        for s in &sig.structs {
            let tparams: Vec<String> = s.generics.iter().map(|g| g.name().to_string()).collect();
            let mut resolved_fields = Vec::new();
            let mut field_spans = HashMap::new();
            if let StructKind::Tuple(tys) = &s.kind {
                for (i, t) in tys.iter().enumerate() {
                    let fname = i.to_string();
                    field_spans.insert(fname.clone(), t.span);
                    match ichor_typeck::resolve_type_expr_in_ctx(
                        t, &structs, &env, &tparams, None, None,
                    ) {
                        Ok(ty) => resolved_fields.push((fname, ty)),
                        Err(e) => errors.push(e.with_file(file.clone())),
                    }
                }
            } else {
                for field in &s.fields {
                    field_spans.insert(field.name.clone(), field.span);
                    match ichor_typeck::resolve_type_expr_in_ctx(
                        &field.ty, &structs, &env, &tparams, None, None,
                    ) {
                        Ok(ty) => resolved_fields.push((field.name.clone(), ty)),
                        Err(e) => errors.push(e.with_file(file.clone())),
                    }
                }
            }
            if let Some(info) = structs.get_mut(&s.name) {
                info.fields = resolved_fields;
                info.field_spans = field_spans;
            }
        }
        for e in &sig.enums {
            let tparams: Vec<String> = e.generics.iter().map(|g| g.name().to_string()).collect();
            let mut variants = Vec::new();
            for (tag_idx, v) in e.variants.iter().enumerate() {
                match &v.kind {
                    VariantKind::Unit => variants.push(EnumVariantInfo {
                        name: v.name.clone(),
                        tag: tag_idx as i64,
                        fields: Vec::new(),
                        tuple_fields: Vec::new(),
                        struct_fields: Vec::new(),
                        is_struct: false,
                        is_tuple: false,
                    }),
                    VariantKind::Tuple(tys) => {
                        let mut fields = Vec::new();
                        let mut named_fields = Vec::new();
                        for (fi, t) in tys.iter().enumerate() {
                            match ichor_typeck::resolve_type_expr_in_ctx(
                                t, &structs, &env, &tparams, None, None,
                            ) {
                                Ok(rt) => {
                                    named_fields.push((format!("_{}", fi), rt.clone()));
                                    fields.push(rt);
                                }
                                Err(err) => {
                                    errors.push(err.with_file(file.clone()));
                                    named_fields.push((format!("_{}", fi), Type::Error));
                                    fields.push(Type::Error);
                                }
                            }
                        }
                        variants.push(EnumVariantInfo {
                            name: v.name.clone(),
                            tag: tag_idx as i64,
                            fields: named_fields,
                            tuple_fields: fields,
                            struct_fields: Vec::new(),
                            is_struct: false,
                            is_tuple: true,
                        });
                    }
                    VariantKind::Struct(fs) => {
                        let mut fields = Vec::new();
                        for f in fs {
                            match ichor_typeck::resolve_type_expr_in_ctx(
                                &f.ty, &structs, &env, &tparams, None, None,
                            ) {
                                Ok(rt) => fields.push((f.name.clone(), rt)),
                                Err(err) => {
                                    errors.push(err.with_file(file.clone()));
                                    fields.push((f.name.clone(), Type::Error));
                                }
                            }
                        }
                        variants.push(EnumVariantInfo {
                            name: v.name.clone(),
                            tag: tag_idx as i64,
                            fields: fields.clone(),
                            tuple_fields: Vec::new(),
                            struct_fields: fields,
                            is_struct: true,
                            is_tuple: false,
                        });
                    }
                }
            }
            if let Some(info) = env.enums.get_mut(&e.name) {
                info.variants = variants;
            }
        }
        for ef in &sig.effects {
            let mut ops = HashMap::new();
            for op in &ef.operations {
                let tparams: Vec<String> =
                    op.generics.iter().map(|g| g.name().to_string()).collect();
                let mut params = Vec::new();
                for p in &op.params {
                    match ichor_typeck::resolve_type_expr_in_ctx(
                        &p.ty, &structs, &env, &tparams, None, None,
                    ) {
                        Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                        Err(err) => errors.push(err.with_file(file.clone())),
                    }
                }
                let return_type = match &op.return_type {
                    Some(rt) => match ichor_typeck::resolve_type_expr_in_ctx(
                        rt, &structs, &env, &tparams, None, None,
                    ) {
                        Ok(ty) => ty,
                        Err(err) => {
                            errors.push(err.with_file(file.clone()));
                            Type::Unit
                        }
                    },
                    None => Type::Unit,
                };
                ops.insert(
                    op.name.clone(),
                    FnSig {
                        name: op.name.clone(),
                        is_unsafe: op.is_unsafe,
                        is_extern: false,
                        extern_abi: None,
                        is_async: op.is_async,
                        params,
                        return_type,
                        multiversion: None,
                        fast_math: false,
                        span: op.span,
                    },
                );
            }
            if let Some(info) = env.effects.get_mut(&ef.name) {
                info.operations = ops;
            }
        }
    }

    // Pass 1b.5: validate struct attributes (@align, @layout(SoA))
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };
        for s in &sig.structs {
            if let Some(align) = s.attrs.align {
                if align == 0 || (align & (align - 1)) != 0 {
                    errors.push(
                        Diagnostic::error(
                            "E0242",
                            format!(
                                "`@align({})` on struct `{}` requires a positive power-of-two alignment",
                                align, s.name
                            ),
                            s.span,
                        )
                        .with_file(file.clone()),
                    );
                }
            }
            if s.attrs.layout_soa && (s.attrs.repr == ReprKind::C || s.attrs.repr == ReprKind::Packed)
            {
                errors.push(
                    Diagnostic::error(
                        "E0240",
                        format!(
                            "struct `{}` cannot combine `@layout(SoA)` with `@repr({})`",
                            s.name,
                            if s.attrs.repr == ReprKind::C {
                                "C"
                            } else {
                                "packed"
                            }
                        ),
                        s.span,
                    )
                    .with_file(file.clone()),
                );
            }
        }
    }

    // Pass 1b.6: detect circular by-value struct type dependencies deterministically
    for mut diag in ichor_typeck::check_struct_type_cycles(&structs) {
        // Attach the defining file of the first struct mentioned in the cycle if known
        if diag.file.is_none() {
            if let Some(first_name) = diag
                .message
                .split('`')
                .nth(1)
                .and_then(|s| s.split(" -> ").next())
            {
                if let Some(f) = struct_files.get(first_name) {
                    diag = diag.with_file(f.clone());
                }
            }
        }
        errors.push(diag);
    }

    // Pass 1c: resolve function signatures, extern fns, statics, consts, impls, and trait impls
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };

        for f in &sig.fn_sigs {
            let modes: Vec<ParamMode> = f.params.iter().map(|p| p.mode).collect();
            param_modes.insert(f.name.clone(), modes);

            if functions.contains_key(&f.name) {
                errors.push(
                    Diagnostic::error(
                        "E0201",
                        format!("duplicate function definition `{}`", f.name),
                        f.span,
                    )
                    .with_file(file.clone()),
                );
                continue;
            }
            let tparams: Vec<String> = f.generics.iter().map(|g| g.name().to_string()).collect();
            if !tparams.is_empty() {
                env.fn_generics.insert(f.name.clone(), tparams.clone());
            }
            let mut params = Vec::new();
            for p in &f.params {
                match ichor_typeck::resolve_type_expr_in_ctx(
                    &p.ty, &structs, &env, &tparams, None, None,
                ) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => errors.push(e.with_file(file.clone())),
                }
            }
            let mut return_type = match &f.return_type {
                Some(rt) => match ichor_typeck::resolve_type_expr_in_ctx(
                    rt, &structs, &env, &tparams, None, None,
                ) {
                    Ok(ty) => ty,
                    Err(e) => {
                        errors.push(e.with_file(file.clone()));
                        Type::Unit
                    }
                },
                None => Type::Unit,
            };
            if !f.fails.is_empty() {
                let mut fail_tys = Vec::new();
                for ft in &f.fails {
                    match ichor_typeck::resolve_type_expr_in_ctx(
                        ft, &structs, &env, &tparams, None, None,
                    ) {
                        Ok(ty) => fail_tys.push(ty),
                        Err(e) => errors.push(e.with_file(file.clone())),
                    }
                }
                let canonical = ichor_typeck::canonicalize_fail_types(&fail_tys);
                if !canonical.is_empty() {
                    return_type = ichor_typeck::synthesize_fails_result_enum(
                        &return_type,
                        &canonical,
                        &mut env.enums,
                        &mut env.fails_result_enums,
                        f.span,
                    );
                }
                env.fn_fails.insert(f.name.clone(), canonical);
            }
            if !f.needs.is_empty() {
                env.fn_needs.insert(
                    f.name.clone(),
                    f.needs.iter().filter_map(|p| p.last().cloned()).collect(),
                );
            }
            let mut multiversion: Option<Vec<String>> = None;
            let mut fast_math = false;
            let mut has_test_attr = false;
            let mut should_panic_span: Option<Span> = None;
            let mut ignore_span: Option<Span> = None;
            for attr in &f.attrs {
                match attr.name.as_str() {
                    "multiversion" => {
                        if attr.args.is_empty() {
                            multiversion = Some(vec![
                                "avx2".to_string(),
                                "sse4_2".to_string(),
                                "baseline".to_string(),
                            ]);
                        } else {
                            let mut targets = Vec::new();
                            for arg in &attr.args {
                                match arg.as_str() {
                                    "avx2" | "avx" | "sse4_2" | "fma" | "bmi1" | "bmi2"
                                    | "baseline" => targets.push(arg.clone()),
                                    other => errors.push(
                                        Diagnostic::error(
                                            "E0234",
                                            format!(
                                                "unsupported multiversion target `{}` (expected avx2, avx, sse4_2, fma, bmi1, bmi2, or baseline)",
                                                other
                                            ),
                                            attr.span,
                                        )
                                        .with_file(file.clone()),
                                    ),
                                }
                            }
                            if !targets.iter().any(|t| t == "baseline") {
                                targets.push("baseline".to_string());
                            }
                            multiversion = Some(targets);
                        }
                    }
                    "fast_math" => fast_math = true,
                    "inline" | "cold" | "hot" => {}
                    "test" => {
                        has_test_attr = true;
                        if !attr.args.is_empty() {
                            errors.push(
                                Diagnostic::error(
                                    "E0237",
                                    "`#[test]` attribute does not accept arguments",
                                    attr.span,
                                )
                                .with_file(file.clone()),
                            );
                        }
                    }
                    "should_panic" => {
                        should_panic_span = Some(attr.span);
                    }
                    "ignore" => {
                        ignore_span = Some(attr.span);
                    }
                    "cfg" => {
                        if attr.args.len() != 1 || attr.args[0] != "test" {
                            errors.push(
                                Diagnostic::error(
                                    "E0237",
                                    "only `#[cfg(test)]` is supported in `#[cfg(...)]`",
                                    attr.span,
                                )
                                .with_file(file.clone()),
                            );
                        }
                    }
                    other => errors.push(
                        Diagnostic::error(
                            "E0235",
                            format!("unknown function attribute `#[{}]`", other),
                            attr.span,
                        )
                        .with_file(file.clone()),
                    ),
                }
            }
            if has_test_attr {
                if !params.is_empty() {
                    errors.push(
                        Diagnostic::error(
                            "E0236",
                            format!(
                                "`#[test]` function `{}` must take zero arguments (found {})",
                                f.name,
                                params.len()
                            ),
                            f.span,
                        )
                        .with_file(file.clone()),
                    );
                }
                if !matches!(return_type, Type::Unit | Type::I64) {
                    errors.push(
                        Diagnostic::error(
                            "E0236",
                            format!(
                                "`#[test]` function `{}` must return `()` or `i64` (found `{}`)",
                                f.name, return_type
                            ),
                            f.span,
                        )
                        .with_file(file.clone()),
                    );
                }
            } else {
                if let Some(sp) = should_panic_span {
                    errors.push(
                        Diagnostic::error(
                            "E0237",
                            format!("`#[should_panic]` on `{}` requires `#[test]`", f.name),
                            sp,
                        )
                        .with_file(file.clone()),
                    );
                }
                if let Some(sp) = ignore_span {
                    errors.push(
                        Diagnostic::error(
                            "E0237",
                            // SAFETY-REVIEW: diagnostic message referencing the Ichor attribute, not a skipped Rust test
                            format!("`#[ignore]` on `{}` requires `#[test]`", f.name),
                            sp,
                        )
                        .with_file(file.clone()),
                    );
                }
            }
            functions.insert(
                f.name.clone(),
                FnSig {
                    name: f.name.clone(),
                    is_unsafe: f.is_unsafe,
                    is_extern: false,
                    extern_abi: None,
                    is_async: f.is_async,
                    params,
                    return_type,
                    multiversion,
                    fast_math,
                    span: f.span,
                },
            );
        }

        for ef in &sig.extern_fns {
            if functions.contains_key(&ef.name) {
                errors.push(
                    Diagnostic::error(
                        "E0201",
                        format!("duplicate function definition `{}`", ef.name),
                        ef.span,
                    )
                    .with_file(file.clone()),
                );
                continue;
            }
            let mut params = Vec::new();
            for p in &ef.params {
                match ichor_typeck::resolve_type_expr_in_ctx(&p.ty, &structs, &env, &[], None, None)
                {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => errors.push(e.with_file(file.clone())),
                }
            }
            let return_type = match &ef.return_type {
                Some(rt) => {
                    match ichor_typeck::resolve_type_expr_in_ctx(rt, &structs, &env, &[], None, None)
                    {
                        Ok(ty) => ty,
                        Err(e) => {
                            errors.push(e.with_file(file.clone()));
                            Type::Unit
                        }
                    }
                }
                None => Type::Unit,
            };
            functions.insert(
                ef.name.clone(),
                FnSig {
                    name: ef.name.clone(),
                    is_unsafe: true,
                    is_extern: true,
                    extern_abi: Some(ef.abi.clone()),
                    is_async: false,
                    params,
                    return_type,
                    multiversion: None,
                    fast_math: false,
                    span: ef.span,
                },
            );
        }

        for st in &sig.statics {
            if statics.contains_key(&st.name) {
                errors.push(
                    Diagnostic::error(
                        "E0201",
                        format!("duplicate static definition `{}`", st.name),
                        st.span,
                    )
                    .with_file(file.clone()),
                );
                continue;
            }
            let ty =
                match ichor_typeck::resolve_type_expr_in_ctx(&st.ty, &structs, &env, &[], None, None)
                {
                    Ok(t) => t,
                    Err(e) => {
                        errors.push(e.with_file(file.clone()));
                        Type::I64
                    }
                };
            statics.insert(
                st.name.clone(),
                StaticInfo {
                    name: st.name.clone(),
                    mutable: st.mutable,
                    is_const: false,
                    ty,
                    init_value: None,
                    span: st.span,
                },
            );
        }

        for c in &sig.consts {
            let ty =
                match ichor_typeck::resolve_type_expr_in_ctx(&c.ty, &structs, &env, &[], None, None)
                {
                    Ok(t) => t,
                    Err(e) => {
                        errors.push(e.with_file(file.clone()));
                        Type::I64
                    }
                };
            statics.insert(
                c.name.clone(),
                StaticInfo {
                    name: c.name.clone(),
                    mutable: false,
                    is_const: true,
                    ty,
                    init_value: None,
                    span: c.span,
                },
            );
        }

        for imp in &sig.impls {
            let impl_tparams: Vec<String> =
                imp.generics.iter().map(|g| g.name().to_string()).collect();
            let self_ty = ichor_typeck::resolve_type_expr_in_ctx(
                &imp.target_type,
                &structs,
                &env,
                &impl_tparams,
                None,
                None,
            )
            .unwrap_or(Type::Error);
            let target_name =
                extract_type_expr_name(&imp.target_type).unwrap_or_else(|| self_ty.to_string());
            let mut assoc_map: HashMap<String, Type> = HashMap::new();
            for ta in &imp.assoc_types {
                if let Ok(resolved) = ichor_typeck::resolve_type_expr_in_ctx(
                    &ta.ty,
                    &structs,
                    &env,
                    &impl_tparams,
                    Some(&self_ty),
                    None,
                ) {
                    assoc_map.insert(ta.name.clone(), resolved);
                }
            }
            if let Some(tref) = &imp.trait_ref {
                if let Some(tname) = extract_type_expr_name(tref) {
                    if let Some(tdef) = env.traits.get(&tname).cloned() {
                        for tm in &tdef.methods {
                            if !imp.methods.iter().any(|m| m.name == tm.sig.name) {
                                if tm.default_body.is_none() {
                                    errors.push(
                                        Diagnostic::error(
                                            "E0246",
                                            format!(
                                                "missing method `{}` in `impl {} for {}`",
                                                tm.sig.name, tname, target_name
                                            ),
                                            imp.span,
                                        )
                                        .with_file(file.clone()),
                                    );
                                } else {
                                    let mut params = Vec::new();
                                    for p in &tm.sig.params {
                                        if let Ok(ty) = ichor_typeck::resolve_type_expr_in_ctx(
                                            &p.ty,
                                            &structs,
                                            &env,
                                            &impl_tparams,
                                            Some(&self_ty),
                                            Some(&assoc_map),
                                        ) {
                                            params.push((p.name.clone(), p.mutable, ty));
                                        }
                                    }
                                    let return_type = match &tm.sig.return_type {
                                        Some(rt) => ichor_typeck::resolve_type_expr_in_ctx(
                                            rt,
                                            &structs,
                                            &env,
                                            &impl_tparams,
                                            Some(&self_ty),
                                            Some(&assoc_map),
                                        )
                                        .unwrap_or(Type::Unit),
                                        None => Type::Unit,
                                    };
                                    let default_sig = FnSig {
                                        name: tm.sig.name.clone(),
                                        is_unsafe: tm.sig.is_unsafe,
                                        is_extern: false,
                                        extern_abi: None,
                                        is_async: tm.sig.is_async,
                                        params,
                                        return_type,
                                        multiversion: None,
                                        fast_math: false,
                                        span: tm.span,
                                    };
                                    env.impl_methods.insert(
                                        (target_name.clone(), tm.sig.name.clone()),
                                        default_sig.clone(),
                                    );
                                    functions
                                        .entry(format!("{}__{}", target_name, tm.sig.name))
                                        .or_insert(default_sig);
                                }
                            }
                        }
                    }
                }
            }
            let mut collected_impl_methods: Vec<(String, String, FnSig, Span)> = Vec::new();
            for m in &imp.methods {
                let mut m_tparams = impl_tparams.clone();
                for g in &m.generics {
                    let gname = g.name().to_string();
                    if !m_tparams.contains(&gname) {
                        m_tparams.push(gname);
                    }
                }
                let mut params = Vec::new();
                for p in &m.params {
                    match ichor_typeck::resolve_type_expr_in_ctx(
                        &p.ty,
                        &structs,
                        &env,
                        &m_tparams,
                        Some(&self_ty),
                        Some(&assoc_map),
                    ) {
                        Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                        Err(e) => errors.push(e.with_file(file.clone())),
                    }
                }
                let mut return_type = match &m.return_type {
                    Some(rt) => match ichor_typeck::resolve_type_expr_in_ctx(
                        rt,
                        &structs,
                        &env,
                        &m_tparams,
                        Some(&self_ty),
                        Some(&assoc_map),
                    ) {
                        Ok(ty) => ty,
                        Err(e) => {
                            errors.push(e.with_file(file.clone()));
                            Type::Unit
                        }
                    },
                    None => Type::Unit,
                };
                if !m.fails.is_empty() {
                    let mut fail_tys = Vec::new();
                    for ft in &m.fails {
                        match ichor_typeck::resolve_type_expr_in_ctx(
                            ft,
                            &structs,
                            &env,
                            &m_tparams,
                            Some(&self_ty),
                            Some(&assoc_map),
                        ) {
                            Ok(ty) => fail_tys.push(ty),
                            Err(e) => errors.push(e.with_file(file.clone())),
                        }
                    }
                    let canonical = ichor_typeck::canonicalize_fail_types(&fail_tys);
                    if !canonical.is_empty() {
                        return_type = ichor_typeck::synthesize_fails_result_enum(
                            &return_type,
                            &canonical,
                            &mut env.enums,
                            &mut env.fails_result_enums,
                            m.span,
                        );
                    }
                    env.impl_method_fails
                        .insert((target_name.clone(), m.name.clone()), canonical);
                }
                if !m.needs.is_empty() {
                    let needs: Vec<String> = m
                        .needs
                        .iter()
                        .filter_map(|p| p.last().cloned())
                        .collect();
                    env.impl_method_needs
                        .insert((target_name.clone(), m.name.clone()), needs);
                }
                let method_fn_sig = FnSig {
                    name: m.name.clone(),
                    is_unsafe: m.is_unsafe,
                    is_extern: false,
                    extern_abi: None,
                    is_async: m.is_async,
                    params,
                    return_type,
                    multiversion: None,
                    fast_math: false,
                    span: m.span,
                };
                let mangled = format!("__impl_{}_{}", target_name, m.name);
                collected_impl_methods.push((
                    m.name.clone(),
                    mangled,
                    method_fn_sig.clone(),
                    m.span,
                ));
                env.impl_methods
                    .insert((target_name.clone(), m.name.clone()), method_fn_sig.clone());
                functions
                    .entry(format!("{}__{}", target_name, m.name))
                    .or_insert(method_fn_sig);
            }
            if let Some(tref) = &imp.trait_ref {
                if let Some(eff_name) = extract_type_expr_name(tref) {
                    if env.effects.contains_key(&eff_name) {
                        let mut eff_subst = HashMap::new();
                        if let TypeExprKind::Generic { args, .. } = &tref.kind {
                            if let Some(eff_info) = env.effects.get(&eff_name) {
                                for (gp, arg) in eff_info.generics.iter().zip(args.iter()) {
                                    if let TypeArg::Type(te) = arg {
                                        if let Ok(resolved) = ichor_typeck::resolve_type_expr_in_ctx(
                                            te,
                                            &structs,
                                            &env,
                                            &impl_tparams,
                                            None,
                                            None,
                                        ) {
                                            eff_subst.insert(gp.clone(), resolved);
                                        }
                                    }
                                }
                            }
                        }
                        let mut eff_errs = Vec::new();
                        ichor_typeck::validate_and_record_effect_impl(
                            &target_name,
                            &eff_name,
                            &eff_subst,
                            &collected_impl_methods,
                            imp.span,
                            &mut env,
                            &mut eff_errs,
                            true,
                        );
                        for e in eff_errs {
                            errors.push(e.with_file(file.clone()));
                        }
                    }
                }
            }
        }

        for ti in &sig.trait_impls {
            if !structs.contains_key(&ti.target_type) {
                errors.push(
                    Diagnostic::error(
                        "E0202",
                        format!(
                            "cannot implement `{}` for unknown struct `{}`",
                            ti.trait_kind, ti.target_type
                        ),
                        ti.span,
                    )
                    .with_file(file.clone()),
                );
                continue;
            }
            if !ti.is_negative && !ti.is_unsafe {
                errors.push(
                    Diagnostic::error(
                        "E0605",
                        format!(
                            "manual implementation of `{}` for `{}` is forbidden in safe code; requires `unsafe impl {} for {} {{}}`",
                            ti.trait_kind, ti.target_type, ti.trait_kind, ti.target_type
                        ),
                        ti.span,
                    )
                    .with_file(file.clone())
                    .with_primary_label(format!("safe `impl {}` is not allowed", ti.trait_kind))
                    .with_note(
                        "Send and Sync are auto-derived; manual positive overrides require `unsafe impl` and an audited safety invariant",
                        None,
                    ),
                );
                continue;
            }
            let key = (ti.target_type.clone(), ti.trait_kind);
            if let std::collections::hash_map::Entry::Vacant(e) = trait_impls.entry(key) {
                e.insert(TraitImplInfo {
                        is_unsafe: ti.is_unsafe,
                        is_negative: ti.is_negative,
                        span: ti.span,
                    });
            } else {
                errors.push(
                    Diagnostic::error(
                        "E0201",
                        format!(
                            "duplicate `{}` implementation for `{}`",
                            ti.trait_kind, ti.target_type
                        ),
                        ti.span,
                    )
                    .with_file(file.clone()),
                );
            }
        }
    }

    let typed = TypedProgram {
        structs,
        enums: env.enums.clone(),
        functions,
        statics,
        trait_impls,
        expr_types: HashMap::new(),
        pattern_binding_types: HashMap::new(),
        method_resolutions: HashMap::new(),
        method_receiver_modes: HashMap::new(),
        warnings: Vec::new(),
        lowered_program: None,
        effects: env.effects.clone(),
        effect_impls: env.effect_impls.clone(),
        fn_needs: env.fn_needs.clone(),
        fn_fails: env.fn_fails.clone(),
        fails_result_enums: env.fails_result_enums.clone(),
        try_catch_err_types: HashMap::new(),
    };
    (
        ResolvedSymbols {
            typed,
            env,
            param_modes,
        },
        errors,
    )
}

const MODULE_SHARDS: usize = 64;

#[inline]
fn hash_key<K: Hash>(key: &K) -> usize {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut h);
    h.finish() as usize
}

/// 64-way module-ID-sharded concurrent map eliminating coarse `RwLock` contention
/// across parallel frontend phases.
struct ShardedModuleMap<V> {
    shards: [RwLock<HashMap<ModuleId, V>>; MODULE_SHARDS],
}

impl<V> ShardedModuleMap<V> {
    fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| RwLock::new(HashMap::new())),
        }
    }

    fn from_map(map: HashMap<ModuleId, V>) -> Self {
        let mut buckets: [HashMap<ModuleId, V>; MODULE_SHARDS] =
            std::array::from_fn(|_| HashMap::new());
        for (k, v) in map {
            buckets[(k.0 as usize) & (MODULE_SHARDS - 1)].insert(k, v);
        }
        Self {
            shards: buckets.map(RwLock::new),
        }
    }

    #[inline]
    fn shard(&self, id: ModuleId) -> &RwLock<HashMap<ModuleId, V>> {
        &self.shards[(id.0 as usize) & (MODULE_SHARDS - 1)]
    }

    fn insert(&self, id: ModuleId, val: V) {
        self.shard(id).write().unwrap().insert(id, val);
    }

    fn remove(&self, id: ModuleId) {
        self.shard(id).write().unwrap().remove(&id);
    }

    fn contains_key(&self, id: ModuleId) -> bool {
        self.shard(id).read().unwrap().contains_key(&id)
    }

    fn clear(&self) {
        for s in &self.shards {
            s.write().unwrap().clear();
        }
    }

    fn is_empty(&self) -> bool {
        self.shards.iter().all(|s| s.read().unwrap().is_empty())
    }

    fn len(&self) -> usize {
        self.shards.iter().map(|s| s.read().unwrap().len()).sum()
    }

    fn keys(&self) -> Vec<ModuleId> {
        let mut out = Vec::new();
        for s in &self.shards {
            out.extend(s.read().unwrap().keys().copied());
        }
        out
    }

    fn with_val<R>(&self, id: ModuleId, f: impl FnOnce(&V) -> R) -> Option<R> {
        let guard = self.shard(id).read().unwrap();
        guard.get(&id).map(f)
    }

    fn with_val_mut<R>(&self, id: ModuleId, f: impl FnOnce(&mut V) -> R) -> Option<R> {
        let mut guard = self.shard(id).write().unwrap();
        guard.get_mut(&id).map(f)
    }
}

impl<V: Clone> ShardedModuleMap<V> {
    fn get_cloned(&self, id: ModuleId) -> Option<V> {
        self.shard(id).read().unwrap().get(&id).cloned()
    }

    fn to_map(&self) -> HashMap<ModuleId, V> {
        let mut out = HashMap::new();
        for s in &self.shards {
            let guard = s.read().unwrap();
            out.extend(guard.iter().map(|(&k, v)| (k, v.clone())));
        }
        out
    }
}

/// 64-way hash-sharded concurrent map for non-`ModuleId` keys (`String`, `(ModuleId, String)`).
struct ShardedMap<K, V> {
    shards: [RwLock<HashMap<K, V>>; MODULE_SHARDS],
}

impl<K: Eq + Hash, V> ShardedMap<K, V> {
    fn new() -> Self {
        Self {
            shards: std::array::from_fn(|_| RwLock::new(HashMap::new())),
        }
    }

    fn from_map(map: HashMap<K, V>) -> Self {
        let mut buckets: [HashMap<K, V>; MODULE_SHARDS] =
            std::array::from_fn(|_| HashMap::new());
        for (k, v) in map {
            let idx = hash_key(&k) & (MODULE_SHARDS - 1);
            buckets[idx].insert(k, v);
        }
        Self {
            shards: buckets.map(RwLock::new),
        }
    }

    #[inline]
    fn shard(&self, key: &K) -> &RwLock<HashMap<K, V>> {
        &self.shards[hash_key(key) & (MODULE_SHARDS - 1)]
    }

    fn insert(&self, key: K, val: V) {
        self.shard(&key).write().unwrap().insert(key, val);
    }

    fn clear(&self) {
        for s in &self.shards {
            s.write().unwrap().clear();
        }
    }

    fn with_val<R>(&self, key: &K, f: impl FnOnce(&V) -> R) -> Option<R> {
        let guard = self.shard(key).read().unwrap();
        guard.get(key).map(f)
    }
}

const BUILTIN_PRELUDE_SRC: &str = r#"
pub enum Option<T> {
    Some(T),
    None,
}
pub enum Result<T, E> {
    Ok(T),
    Err(E),
}
"#;

fn inject_builtin_prelude_items(items: &mut Vec<Item>) {
    let has_option = items
        .iter()
        .any(|it| matches!(it, Item::Enum(e) if e.name == "Option"));
    let has_result = items
        .iter()
        .any(|it| matches!(it, Item::Enum(e) if e.name == "Result"));
    if has_option && has_result {
        return;
    }
    let Ok(tokens) = ichor_lexer::lex(BUILTIN_PRELUDE_SRC) else {
        return;
    };
    let Ok(prelude_prog) = ichor_parser::parse_with_module_id(&tokens, ModuleId::PRELUDE) else {
        return;
    };
    let mut to_prepend = Vec::new();
    for item in prelude_prog.items {
        if let Item::Enum(ref e) = item {
            if (e.name == "Option" && has_option) || (e.name == "Result" && has_result) {
                continue;
            }
        }
        to_prepend.push(item);
    }
    if to_prepend.is_empty() {
        return;
    }
    let old = std::mem::take(items);
    *items = to_prepend;
    items.extend(old);
}

/// Per-expression method resolution map for a lowered module or specialization.
pub type MethodResolutionsMap = HashMap<(ModuleId, LocalExprId), (String, Option<bool>)>;

/// Lowered per-module artifacts ready for MIR lowering and object codegen.
#[derive(Debug, Clone)]
pub struct LoweredModuleCodegen {
    pub module_program: Program,
    pub specializations: Vec<Item>,
    pub typed: TypedProgram,
    /// Per-specialization check maps keyed by mangled specialization function name,
    /// kept separate from `typed` to prevent `LocalExprId` collisions across
    /// multiple monomorphizations of the same generic template.
    pub spec_expr_types: HashMap<String, HashMap<(ModuleId, LocalExprId), Type>>,
    pub spec_pattern_binding_types: HashMap<String, HashMap<(Span, String), Type>>,
    pub spec_method_resolutions: HashMap<String, MethodResolutionsMap>,
}

fn base_type_name_for_lowering(ty: &TypeExpr) -> String {
    match &ty.kind {
        TypeExprKind::Named(n) => n.clone(),
        TypeExprKind::Generic { name, .. } => name.clone(),
        TypeExprKind::Path(segs) => segs.last().cloned().unwrap_or_default(),
        _ => ichor_typeck::mangle_type_expr(ty),
    }
}

/// Stateful incremental frontend session backed by the red-green `QueryRuntime`.
///
/// Can be reused in-memory across revisions OR hydrated from / persisted to a local sharded
/// disk cache (`query-index.bin` + `query-modules/<id>.bin`).
pub struct IncrementalFrontend {
    runtime: QueryRuntime,
    compiler_version: String,
    cache_dir: RwLock<Option<PathBuf>>,
    path_to_id: ShardedMap<String, ModuleId>,
    id_to_path: ShardedModuleMap<String>,
    next_module_id: AtomicU64,
    // Persistent across revisions / disk cache (64-way module-ID sharded):
    module_file_meta: ShardedModuleMap<CachedFileMeta>,
    module_imports: ShardedModuleMap<Vec<ModuleId>>,
    module_signatures: ShardedModuleMap<CachedModuleSignature>,
    module_fn_names: ShardedModuleMap<Vec<String>>,
    module_has_statics: ShardedModuleMap<bool>,
    module_uses_normative: ShardedModuleMap<bool>,
    module_needs_lowering: ShardedModuleMap<bool>,
    module_has_non_cranelift_sig: ShardedModuleMap<bool>,
    module_spec_deps: ShardedModuleMap<Vec<String>>,
    module_shard_summaries: ShardedModuleMap<ModuleShardSummary>,
    // Sharded & delta persistence tracking:
    loaded_sigs: ShardedModuleMap<bool>,
    loaded_caps: ShardedModuleMap<bool>,
    loaded_shards: ShardedModuleMap<bool>,
    dirty_shards: ShardedModuleMap<bool>,
    accumulated_delta_modules: ShardedModuleMap<bool>,
    base_index_revision: AtomicU64,
    delta_revisions: AtomicU32,
    index_dirty: AtomicBool,
    // External `mod name;` tracking (`target_mod_id -> mod_name`):
    mod_loaded: ShardedModuleMap<String>,
    // Tracks whether a parsed module declares any external `mod name;` item in this session:
    module_has_external_mod: ShardedModuleMap<bool>,
    // Ephemeral per-session parsed ASTs, lowered modules, and typechecked expression maps
    // (only populated for dirty modules!):
    parsed_asts: ShardedModuleMap<Arc<Program>>,
    lowered_modules: ShardedModuleMap<Arc<LoweredModuleCodegen>>,
    fn_expr_types: ShardedMap<(ModuleId, String), HashMap<(ModuleId, LocalExprId), Type>>,
    // In-memory source overlays (e.g., unsaved editor buffers in ichor-lsp) consulted before disk:
    source_overlays: RwLock<HashMap<String, String>>,
    ensure_parsed_ast_calls: AtomicU64,
    resolve_symbols_calls: AtomicU64,
    cap_summary_loads: AtomicU64,
}

impl IncrementalFrontend {
    /// Creates a fresh empty incremental frontend session.
    pub fn new(compiler_version: impl Into<String>) -> Self {
        Self {
            runtime: QueryRuntime::new(Revision(1)),
            compiler_version: compiler_version.into(),
            cache_dir: RwLock::new(None),
            path_to_id: ShardedMap::new(),
            id_to_path: ShardedModuleMap::new(),
            next_module_id: AtomicU64::new(1),
            module_file_meta: ShardedModuleMap::new(),
            module_imports: ShardedModuleMap::new(),
            module_signatures: ShardedModuleMap::new(),
            module_fn_names: ShardedModuleMap::new(),
            module_has_statics: ShardedModuleMap::new(),
            module_uses_normative: ShardedModuleMap::new(),
            module_needs_lowering: ShardedModuleMap::new(),
            module_has_non_cranelift_sig: ShardedModuleMap::new(),
            module_spec_deps: ShardedModuleMap::new(),
            module_shard_summaries: ShardedModuleMap::new(),
            loaded_sigs: ShardedModuleMap::new(),
            loaded_caps: ShardedModuleMap::new(),
            loaded_shards: ShardedModuleMap::new(),
            dirty_shards: ShardedModuleMap::new(),
            accumulated_delta_modules: ShardedModuleMap::new(),
            base_index_revision: AtomicU64::new(0),
            delta_revisions: AtomicU32::new(0),
            index_dirty: AtomicBool::new(true),
            mod_loaded: ShardedModuleMap::new(),
            module_has_external_mod: ShardedModuleMap::new(),
            parsed_asts: ShardedModuleMap::new(),
            lowered_modules: ShardedModuleMap::new(),
            fn_expr_types: ShardedMap::new(),
            source_overlays: RwLock::new(HashMap::new()),
            ensure_parsed_ast_calls: AtomicU64::new(0),
            resolve_symbols_calls: AtomicU64::new(0),
            cap_summary_loads: AtomicU64::new(0),
        }
    }

    /// Loads an incremental frontend session from `cache_dir/query-index.bin`, replaying
    /// `cache_dir/query-cache.delta` on top if present.
    /// Per-module shards (`query-modules/<id>.bin`) and their `CachedCapabilitySummary` payloads
    /// are loaded lazily on demand.
    /// If either file is corrupt or has a mismatched `CACHE_FORMAT_VERSION` or compiler version,
    /// safely falls back to a clean session without panicking.
    pub fn load_or_new(cache_dir: &Path, compiler_version: &str) -> Self {
        let index_path = cache_dir.join(CACHE_INDEX_FILENAME);
        let delta_path = cache_dir.join(CACHE_DELTA_FILENAME);
        match load_query_index(&index_path, compiler_version) {
            Ok(mut data) => {
                let base_rev = data.revision;
                let mut delta_count = 0u32;
                let mut acc_delta_mods: HashMap<ModuleId, bool> = HashMap::new();

                match load_query_delta(&delta_path, compiler_version) {
                    Ok(delta) => {
                        if delta.base_revision != base_rev {
                            let fresh = Self::new(compiler_version);
                            fresh.runtime.mark_disk_cache_fallback();
                            return fresh;
                        }
                        delta_count = delta.delta_count;
                        for (id, _) in &delta.modules {
                            acc_delta_mods.insert(*id, true);
                        }
                        for &id in delta.module_file_meta.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_imports.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_has_statics.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_uses_normative.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_needs_lowering.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_has_non_cranelift_sig.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_spec_deps.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for &id in delta.module_shard_summaries.keys() {
                            acc_delta_mods.insert(id, true);
                        }
                        for k in delta.index_memos.keys() {
                            acc_delta_mods.insert(k.module_id(), true);
                        }
                        apply_query_delta(&mut data, delta);
                    }
                    Err(CacheLoadError::NotFound) => {
                        // No delta file (e.g. freshly compacted or deleted): load base index cleanly.
                    }
                    Err(_) => {
                        // Corrupt or mismatched delta file: fall back cleanly without panicking.
                        let fresh = Self::new(compiler_version);
                        fresh.runtime.mark_disk_cache_fallback();
                        return fresh;
                    }
                }

                let mut path_to_id = HashMap::new();
                let mut id_to_path = HashMap::new();
                let mut max_id = 0u64;
                for (id, p) in data.modules {
                    max_id = max_id.max(id.0 as u64);
                    path_to_id.insert(p.clone(), id);
                    id_to_path.insert(id, p);
                }
                let next_rev = data.revision.next();
                Self {
                    runtime: QueryRuntime::from_loaded_memos(next_rev, data.index_memos, true, false),
                    compiler_version: compiler_version.to_string(),
                    cache_dir: RwLock::new(Some(cache_dir.to_path_buf())),
                    path_to_id: ShardedMap::from_map(path_to_id),
                    id_to_path: ShardedModuleMap::from_map(id_to_path),
                    next_module_id: AtomicU64::new(max_id + 1),
                    module_file_meta: ShardedModuleMap::from_map(data.module_file_meta),
                    module_imports: ShardedModuleMap::from_map(data.module_imports),
                    module_signatures: ShardedModuleMap::new(),
                    module_fn_names: ShardedModuleMap::new(),
                    module_has_statics: ShardedModuleMap::from_map(data.module_has_statics),
                    module_uses_normative: ShardedModuleMap::from_map(data.module_uses_normative),
                    module_needs_lowering: ShardedModuleMap::from_map(data.module_needs_lowering),
                    module_has_non_cranelift_sig: ShardedModuleMap::from_map(
                        data.module_has_non_cranelift_sig,
                    ),
                    module_spec_deps: ShardedModuleMap::from_map(data.module_spec_deps),
                    module_shard_summaries: ShardedModuleMap::from_map(data.module_shard_summaries),
                    loaded_sigs: ShardedModuleMap::new(),
                    loaded_caps: ShardedModuleMap::new(),
                    loaded_shards: ShardedModuleMap::new(),
                    dirty_shards: ShardedModuleMap::new(),
                    accumulated_delta_modules: ShardedModuleMap::from_map(acc_delta_mods),
                    base_index_revision: AtomicU64::new(base_rev.0),
                    delta_revisions: AtomicU32::new(delta_count),
                    index_dirty: AtomicBool::new(false),
                    mod_loaded: ShardedModuleMap::new(),
                    module_has_external_mod: ShardedModuleMap::new(),
                    parsed_asts: ShardedModuleMap::new(),
                    lowered_modules: ShardedModuleMap::new(),
                    fn_expr_types: ShardedMap::new(),
                    source_overlays: RwLock::new(HashMap::new()),
                    ensure_parsed_ast_calls: AtomicU64::new(0),
                    resolve_symbols_calls: AtomicU64::new(0),
                    cap_summary_loads: AtomicU64::new(0),
                }
            }
            Err(CacheLoadError::NotFound) => {
                let fresh = Self::new(compiler_version);
                if cache_dir.join(LEGACY_CACHE_FILENAME).is_file()
                    || delta_path.is_file()
                {
                    fresh.runtime.mark_disk_cache_fallback();
                }
                fresh
            }
            Err(_) => {
                let fresh = Self::new(compiler_version);
                fresh.runtime.mark_disk_cache_fallback();
                fresh
            }
        }
    }

    /// Returns the current query revision number.
    pub fn current_revision(&self) -> Revision {
        self.runtime.current_revision()
    }

    /// Returns how many times `resolve_symbols_from_signatures` was invoked in this session.
    pub fn resolve_symbols_calls(&self) -> u64 {
        self.resolve_symbols_calls.load(Ordering::Relaxed)
    }

    /// Returns how many deferred `CachedCapabilitySummary` payloads were deserialized from disk
    /// in this session.
    pub fn cap_summary_loads(&self) -> u64 {
        self.cap_summary_loads.load(Ordering::Relaxed)
    }

    /// Returns the packed `CAP_FLAG_*` runtime-slice intrinsic flags for `mod_id` from the
    /// lightweight index without loading its module shard or deserializing `CachedCapabilitySummary`.
    pub fn module_intrinsic_flags(&self, mod_id: ModuleId) -> Option<u8> {
        if self.loaded_caps.contains_key(mod_id) {
            if let Some(flags) = self
                .module_signatures
                .with_val(mod_id, |s| s.cap_summary.intrinsic_flags())
            {
                return Some(flags);
            }
        }
        self.module_shard_summaries
            .with_val(mod_id, |s| s.cap_intrinsic_flags)
    }

    /// Returns `true` if `path` currently has an in-memory source overlay registered.
    fn has_source_overlay(&self, path: &Path) -> bool {
        let overlays = self.source_overlays.read().unwrap();
        if overlays.is_empty() {
            return false;
        }
        let raw = path.to_string_lossy();
        if overlays.contains_key(raw.as_ref()) {
            return true;
        }
        let (_, key) = canonical_path_str(path);
        overlays.contains_key(&key)
    }

    /// Registers or updates an in-memory source overlay for `path`.
    ///
    /// Overlays take precedence over disk contents during `FileSource` queries, allowing
    /// IDE/LSP sessions to analyze unsaved multi-file edits without writing to disk.
    pub fn set_source_overlay(&self, path: &Path, text: String) {
        let (_, key) = canonical_path_str(path);
        let raw = path.to_string_lossy().to_string();
        let mut overlays = self.source_overlays.write().unwrap();
        overlays.insert(key.clone(), text.clone());
        if raw != key {
            overlays.insert(raw, text);
        }
    }

    /// Removes an in-memory source overlay for `path`, falling back to disk contents.
    pub fn remove_source_overlay(&self, path: &Path) {
        let (_, key) = canonical_path_str(path);
        let raw = path.to_string_lossy().to_string();
        let mut overlays = self.source_overlays.write().unwrap();
        overlays.remove(&key);
        if raw != key {
            overlays.remove(&raw);
        }
    }

    /// Clears all in-memory source overlays.
    pub fn clear_source_overlays(&self) {
        self.source_overlays.write().unwrap().clear();
    }

    /// Reads the source text for `path`, checking in-memory overlays before falling back to disk.
    pub fn read_source(&self, path: &Path) -> Result<String, String> {
        {
            let overlays = self.source_overlays.read().unwrap();
            if !overlays.is_empty() {
                let raw = path.to_string_lossy();
                if let Some(src) = overlays.get(raw.as_ref()) {
                    return Ok(src.clone());
                }
                let (_, key) = canonical_path_str(path);
                if let Some(src) = overlays.get(&key) {
                    return Ok(src.clone());
                }
            }
        }
        std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read `{}`: {}", path.display(), e))
    }

    /// Recovers a module whose shard is missing or corrupt by re-parsing and extracting its
    /// signature without panicking or invalidating clean sibling modules.
    fn recover_corrupt_module_shard(&self, mod_id: ModuleId) {
        self.runtime.remove_module_shard_memos(mod_id);
        self.module_shard_summaries
            .insert(mod_id, ModuleShardSummary::default());
        if let Some(prog) = self.ensure_parsed_ast(mod_id, None, None) {
            let src = self
                .id_to_path
                .get_cloned(mod_id)
                .and_then(|p| self.read_source(Path::new(&p)).ok());
            let (sig, fn_names, has_statics) = extract_module_signature(&prog, src.as_deref());
            let non_clif = !sig.extern_fns.is_empty()
                || !sig.statics.is_empty()
                || sig.fn_sigs.iter().any(|f| f.is_async);
            self.module_needs_lowering
                .insert(mod_id, sig.needs_lowering);
            self.module_has_non_cranelift_sig.insert(mod_id, non_clif);
            self.module_uses_normative
                .insert(mod_id, sig.uses_normative);
            self.module_signatures.insert(mod_id, sig);
            self.module_fn_names.insert(mod_id, fn_names);
            self.module_has_statics.insert(mod_id, has_statics);
        }
        self.dirty_shards.insert(mod_id, true);
        self.accumulated_delta_modules.insert(mod_id, true);
        self.index_dirty.store(true, Ordering::Relaxed);
        self.loaded_sigs.insert(mod_id, true);
        self.loaded_caps.insert(mod_id, true);
        self.loaded_shards.insert(mod_id, true);
    }

    /// Lazily loads ONLY the core `CachedModuleSignature` (skipping `CachedCapabilitySummary`,
    /// `fn_names`, and `memos` via the shard's byte-offset table) for `mod_id`.
    fn ensure_module_signature_loaded(&self, mod_id: ModuleId) {
        if self.loaded_sigs.contains_key(mod_id) {
            return;
        }
        if self.module_signatures.contains_key(mod_id) {
            self.loaded_sigs.insert(mod_id, true);
            return;
        }
        let cache_dir_opt = self.cache_dir.read().unwrap().clone();
        if let Some(ref cache_dir) = cache_dir_opt {
            if self.module_shard_summaries.contains_key(mod_id) {
                let sp = module_shard_path(cache_dir, mod_id);
                match load_module_shard_signature_only(&sp, &self.compiler_version, mod_id) {
                    Ok(sig_opt) => {
                        if let Some(sig) = sig_opt {
                            self.module_signatures.insert(mod_id, sig);
                        }
                        self.loaded_sigs.insert(mod_id, true);
                        return;
                    }
                    Err(_) => {
                        self.recover_corrupt_module_shard(mod_id);
                        return;
                    }
                }
            }
        }
        self.loaded_sigs.insert(mod_id, true);
    }

    /// Lazily loads ONLY the deferred `CachedCapabilitySummary` for `mod_id` from its shard's
    /// byte-offset table when capability checks or red-module queries request it.
    fn ensure_module_cap_summary_loaded(&self, mod_id: ModuleId) {
        if self.loaded_caps.contains_key(mod_id) {
            return;
        }
        self.ensure_module_signature_loaded(mod_id);
        if self.loaded_caps.contains_key(mod_id) {
            return;
        }
        let cache_dir_opt = self.cache_dir.read().unwrap().clone();
        if let Some(ref cache_dir) = cache_dir_opt {
            if self.module_shard_summaries.contains_key(mod_id) {
                let sp = module_shard_path(cache_dir, mod_id);
                match load_module_shard_cap_summary(&sp, &self.compiler_version, mod_id) {
                    Ok(Some(cap)) => {
                        self.cap_summary_loads.fetch_add(1, Ordering::Relaxed);
                        let _ = self.module_signatures.with_val_mut(mod_id, |sig| {
                            sig.cap_summary = cap;
                        });
                        self.loaded_caps.insert(mod_id, true);
                        return;
                    }
                    Ok(None) => {
                        self.loaded_caps.insert(mod_id, true);
                        return;
                    }
                    Err(_) => {
                        self.recover_corrupt_module_shard(mod_id);
                        return;
                    }
                }
            }
        }
        self.loaded_caps.insert(mod_id, true);
    }

    /// Lazily loads a module's shard (`fn_names` + `memos`, and core signature if not yet loaded)
    /// without eagerly deserializing `CachedCapabilitySummary`.
    /// If the shard is missing or corrupt, transparently falls back to parsing the module and
    /// extracting its signature, marking the shard dirty for repair on `save_to_dir`.
    fn ensure_module_shard_loaded(&self, mod_id: ModuleId) {
        if self.loaded_shards.contains_key(mod_id) {
            return;
        }
        self.ensure_module_signature_loaded(mod_id);
        if self.loaded_shards.contains_key(mod_id) {
            return;
        }
        let cache_dir_opt = self.cache_dir.read().unwrap().clone();
        if let Some(ref cache_dir) = cache_dir_opt {
            if self.module_shard_summaries.contains_key(mod_id) {
                let sp = module_shard_path(cache_dir, mod_id);
                match load_module_shard_memos(&sp, &self.compiler_version, mod_id) {
                    Ok((fn_names, memos)) => {
                        self.module_fn_names.insert(mod_id, fn_names);
                        self.runtime.insert_loaded_memos(memos);
                        self.loaded_shards.insert(mod_id, true);
                        return;
                    }
                    Err(_) => {
                        self.recover_corrupt_module_shard(mod_id);
                        return;
                    }
                }
            }
        }
        self.loaded_shards.insert(mod_id, true);
    }

    /// Persists only dirty module shards (`query-modules/<id>.bin`) and either a compact
    /// `query-cache.delta` (without rewriting `query-index.bin`) or a compacted `query-index.bin`
    /// snapshot when delta entries exceed the configured ratio or revision limit.
    /// Skips all disk writes when nothing changed.
    pub fn save_to_dir(&self, cache_dir: &Path) -> Result<(), String> {
        let index_path = cache_dir.join(CACHE_INDEX_FILENAME);
        let delta_path = cache_dir.join(CACHE_DELTA_FILENAME);
        let dirty_mod_ids = self.dirty_shards.keys();
        if !self.runtime.is_dirty()
            && !self.index_dirty.load(Ordering::Relaxed)
            && dirty_mod_ids.is_empty()
            && index_path.is_file()
        {
            return Ok(());
        }

        // Write ONLY dirty module shards; never touch or re-hash clean module shards.
        for &mid in &dirty_mod_ids {
            if self.module_signatures.contains_key(mid) && !self.loaded_caps.contains_key(mid) {
                self.ensure_module_cap_summary_loaded(mid);
            }
            let shard_memos = self.runtime.snapshot_module_shard_memos(mid);
            let shard = ModuleShardData {
                compiler_version: self.compiler_version.clone(),
                module_id: mid,
                signature: self.module_signatures.get_cloned(mid),
                fn_names: self.module_fn_names.get_cloned(mid).unwrap_or_default(),
                memos: shard_memos,
            };
            let sp = module_shard_path(cache_dir, mid);
            save_module_shard(&sp, &shard)?;
            self.accumulated_delta_modules.insert(mid, true);
        }

        let cur_rev = self.runtime.current_revision();
        let base_rev = self.base_index_revision.load(Ordering::Relaxed);
        let next_delta_count = self.delta_revisions.load(Ordering::Relaxed).saturating_add(1);
        let total_modules = self.id_to_path.len();
        let delta_mod_ids = self.accumulated_delta_modules.keys();

        let should_compact = !index_path.is_file()
            || base_rev == 0
            || total_modules == 0
            || next_delta_count >= DELTA_COMPACT_MAX_REVISIONS
            || delta_mod_ids.len().saturating_mul(DELTA_COMPACT_MODULE_RATIO_DEN)
                >= total_modules.saturating_mul(DELTA_COMPACT_MODULE_RATIO_NUM);

        if should_compact {
            let modules: Vec<(ModuleId, String)> = self.id_to_path.to_map().into_iter().collect();
            let idx = QueryIndexData {
                compiler_version: self.compiler_version.clone(),
                revision: cur_rev,
                modules,
                module_file_meta: self.module_file_meta.to_map(),
                module_imports: self.module_imports.to_map(),
                module_has_statics: self.module_has_statics.to_map(),
                module_uses_normative: self.module_uses_normative.to_map(),
                module_needs_lowering: self.module_needs_lowering.to_map(),
                module_has_non_cranelift_sig: self.module_has_non_cranelift_sig.to_map(),
                module_spec_deps: self.module_spec_deps.to_map(),
                module_shard_summaries: self.module_shard_summaries.to_map(),
                index_memos: self.runtime.snapshot_index_memos(),
            };
            save_query_index(&index_path, &idx)?;
            let _ = std::fs::remove_file(&delta_path);
            self.base_index_revision.store(cur_rev.0, Ordering::Relaxed);
            self.delta_revisions.store(0, Ordering::Relaxed);
            self.accumulated_delta_modules.clear();
        } else {
            let delta_mod_set: HashSet<ModuleId> = delta_mod_ids.iter().copied().collect();
            let mut modules = Vec::with_capacity(delta_mod_ids.len());
            let mut module_file_meta = HashMap::new();
            let mut module_imports = HashMap::new();
            let mut module_has_statics = HashMap::new();
            let mut module_uses_normative = HashMap::new();
            let mut module_needs_lowering = HashMap::new();
            let mut module_has_non_cranelift_sig = HashMap::new();
            let mut module_spec_deps = HashMap::new();
            let mut module_shard_summaries = HashMap::new();

            for &mid in &delta_mod_ids {
                if let Some(p) = self.id_to_path.get_cloned(mid) {
                    modules.push((mid, p));
                }
                if let Some(v) = self.module_file_meta.get_cloned(mid) {
                    module_file_meta.insert(mid, v);
                }
                if let Some(v) = self.module_imports.get_cloned(mid) {
                    module_imports.insert(mid, v);
                }
                if let Some(v) = self.module_has_statics.get_cloned(mid) {
                    module_has_statics.insert(mid, v);
                }
                if let Some(v) = self.module_uses_normative.get_cloned(mid) {
                    module_uses_normative.insert(mid, v);
                }
                if let Some(v) = self.module_needs_lowering.get_cloned(mid) {
                    module_needs_lowering.insert(mid, v);
                }
                if let Some(v) = self.module_has_non_cranelift_sig.get_cloned(mid) {
                    module_has_non_cranelift_sig.insert(mid, v);
                }
                if let Some(v) = self.module_spec_deps.get_cloned(mid) {
                    module_spec_deps.insert(mid, v);
                }
                if let Some(v) = self.module_shard_summaries.get_cloned(mid) {
                    module_shard_summaries.insert(mid, v);
                }
            }

            let base_revision = Revision(base_rev);
            let mut index_memos = HashMap::new();
            for (k, m) in self.runtime.snapshot_index_memos() {
                if delta_mod_set.contains(&k.module_id()) || m.changed_at > base_revision {
                    index_memos.insert(k, m);
                }
            }

            let delta = QueryDeltaData {
                compiler_version: self.compiler_version.clone(),
                base_revision,
                revision: cur_rev,
                delta_count: next_delta_count,
                modules,
                module_file_meta,
                module_imports,
                module_has_statics,
                module_uses_normative,
                module_needs_lowering,
                module_has_non_cranelift_sig,
                module_spec_deps,
                module_shard_summaries,
                index_memos,
            };
            save_query_delta(&delta_path, &delta)?;
            self.delta_revisions.store(next_delta_count, Ordering::Relaxed);
        }

        *self.cache_dir.write().unwrap() = Some(cache_dir.to_path_buf());
        self.dirty_shards.clear();
        self.index_dirty.store(false, Ordering::Relaxed);
        self.runtime.clear_dirty();
        Ok(())
    }

    /// Advances the session to a new revision (for repeated in-memory incremental checks).
    pub fn next_revision(&self) {
        self.runtime.bump_revision();
        self.parsed_asts.clear();
        self.lowered_modules.clear();
        self.fn_expr_types.clear();
        self.ensure_parsed_ast_calls.store(0, Ordering::Relaxed);
        self.resolve_symbols_calls.store(0, Ordering::Relaxed);
        self.cap_summary_loads.store(0, Ordering::Relaxed);
    }

    /// Returns the number of `ensure_parsed_ast` calls made in the current revision.
    pub fn ensure_parsed_ast_calls(&self) -> u64 {
        self.ensure_parsed_ast_calls.load(Ordering::Relaxed)
    }

    /// Returns the `FileSource` fingerprint recorded for `mod_id` in the current session.
    pub fn module_source_fingerprint(&self, mod_id: ModuleId) -> Option<Fingerprint> {
        self.runtime
            .get_memo(&QueryKey::FileSource(mod_id))
            .map(|m| m.value_fingerprint)
    }

    /// Returns the `ModuleSignature` fingerprint recorded for `mod_id` in the current session.
    pub fn module_signature_fingerprint(&self, mod_id: ModuleId) -> Option<Fingerprint> {
        self.runtime
            .get_memo(&QueryKey::ModuleSignature(mod_id))
            .map(|m| m.value_fingerprint)
    }

    /// Returns the `NameResolution` fingerprint recorded for `entry_id` in the current session.
    pub fn name_resolution_fingerprint(&self, entry_id: ModuleId) -> Option<Fingerprint> {
        self.runtime
            .get_memo(&QueryKey::NameResolution(entry_id))
            .map(|m| m.value_fingerprint)
    }

    /// Returns the `ModuleNameResolution` fingerprint recorded for `mod_id` in the current session.
    pub fn module_name_resolution_fingerprint(&self, mod_id: ModuleId) -> Option<Fingerprint> {
        self.runtime
            .get_memo(&QueryKey::ModuleNameResolution(mod_id))
            .map(|m| m.value_fingerprint)
    }

    /// Returns the canonical file path string for `mod_id`.
    pub fn module_path_str(&self, mod_id: ModuleId) -> Option<String> {
        self.id_to_path.get_cloned(mod_id)
    }

    /// Returns the `mod` name if `mod_id` was loaded via an external `mod <name>;` declaration.
    pub fn mod_loaded_name(&self, mod_id: ModuleId) -> Option<String> {
        self.mod_loaded.get_cloned(mod_id)
    }

    /// Returns `true` if any module in this session was loaded via an external `mod <name>;` declaration.
    pub fn has_mod_loaded(&self) -> bool {
        !self.mod_loaded.is_empty()
    }

    /// Ensures `mod_loaded` is populated even on warm disk-cache runs where
    /// `query_module_imports` hit green. Uses an in-memory source scan first so
    /// projects without external `mod` declarations perform zero parses and zero disk I/O.
    pub fn ensure_mod_loaded_populated(&self, topo_order: &[ModuleId]) {
        if !self.mod_loaded.is_empty() || topo_order.len() <= 1 {
            return;
        }
        for &mid in topo_order {
            let has_external_mod = self.module_has_external_mod.get_cloned(mid).unwrap_or_else(|| {
                self.module_shard_summaries
                    .with_val(mid, |s| (s.cap_intrinsic_flags & CAP_FLAG_HAS_EXTERNAL_MOD) != 0)
                    .unwrap_or(false)
            });
            if !has_external_mod {
                continue;
            }
            let cur_path = PathBuf::from(self.module_path(mid));
            let Ok(src) = self.read_source(&cur_path) else {
                continue;
            };
            if !src.contains("mod ") {
                continue;
            }
            let Some(prog) = self.ensure_parsed_ast(mid, None, None) else {
                continue;
            };
            let parent = cur_path.parent().unwrap_or_else(|| Path::new("."));
            for item in &prog.items {
                if let Item::Mod(m) = item {
                    if m.items.is_none() {
                        let direct = parent.join(format!("{}.ichor", m.name));
                        let dir_mod = parent.join(&m.name).join("mod.ichor");
                        let target = if direct.is_file() {
                            Some(direct)
                        } else if dir_mod.is_file() {
                            Some(dir_mod)
                        } else {
                            None
                        };
                        if let Some(target) = target {
                            let (_, canon) = canonical_path_str(&target);
                            if let Some(target_id) = self.path_to_id.with_val(&canon, |id| *id) {
                                self.mod_loaded.insert(target_id, m.name.clone());
                            }
                        }
                    }
                }
            }
        }
    }

    /// Returns the resolved direct imports of `mod_id`.
    pub fn module_imports_of(&self, mod_id: ModuleId) -> Vec<ModuleId> {
        self.module_imports.get_cloned(mod_id).unwrap_or_default()
    }

    /// Returns `mod_id` and all its transitive imports in deterministic post-order
    /// (dependencies before dependents, `mod_id` last), guarding against import cycles.
    pub fn transitive_imports_topo(&self, mod_id: ModuleId) -> Vec<ModuleId> {
        let mut visited: HashSet<ModuleId> = HashSet::new();
        let mut order: Vec<ModuleId> = Vec::new();

        fn dfs(
            mid: ModuleId,
            imports_map: &ShardedModuleMap<Vec<ModuleId>>,
            visited: &mut HashSet<ModuleId>,
            order: &mut Vec<ModuleId>,
        ) {
            if !visited.insert(mid) {
                return;
            }
            if let Some(deps) = imports_map.get_cloned(mid) {
                for dep in deps {
                    dfs(dep, imports_map, visited, order);
                }
            }
            order.push(mid);
        }

        dfs(mod_id, &self.module_imports, &mut visited, &mut order);
        order
    }

    /// Returns the parsed AST for `mod_id`, lazily lexing and parsing it if it was green.
    pub fn ensure_parsed_ast_for_codegen(&self, mod_id: ModuleId) -> Option<Arc<Program>> {
        self.ensure_parsed_ast(mod_id, None, None)
    }

    /// Returns the sorted list of `ModuleId`s whose ASTs were parsed during this session.
    pub fn parsed_module_ids(&self) -> Vec<ModuleId> {
        let mut ids = self.parsed_asts.keys();
        ids.sort();
        ids
    }

    /// Returns `true` if `mod_id` uses normative language features.
    pub fn module_uses_normative(&self, mod_id: ModuleId) -> bool {
        self.module_signatures
            .with_val(mod_id, |s| s.uses_normative)
            .or_else(|| self.module_uses_normative.get_cloned(mod_id))
            .unwrap_or(false)
    }

    /// Returns `true` if any module in `topo_order` uses normative language features.
    pub fn any_module_uses_normative(&self, topo_order: &[ModuleId]) -> bool {
        topo_order.iter().any(|&mid| self.module_uses_normative(mid))
    }

    /// Returns `true` if `mod_id` requires per-module AST lowering
    /// (generic definitions/instantiations, inline `mod`, closures, or `PathCall`).
    pub fn module_needs_lowering(&self, mod_id: ModuleId) -> bool {
        self.module_needs_lowering
            .get_cloned(mod_id)
            .or_else(|| self.module_signatures.with_val(mod_id, |s| s.needs_lowering))
            .unwrap_or(false)
    }

    /// Returns `true` if any module in `topo_order` requires AST lowering.
    pub fn any_module_needs_lowering(&self, topo_order: &[ModuleId]) -> bool {
        topo_order.iter().any(|&mid| self.module_needs_lowering(mid))
    }

    /// Returns the cached list of mangled specialization function names used by `mod_id`.
    pub fn module_spec_deps(&self, mod_id: ModuleId) -> Vec<String> {
        self.module_spec_deps.get_cloned(mod_id).unwrap_or_default()
    }

    /// Records the mangled specialization function names used by `mod_id`.
    pub fn set_module_spec_deps(&self, mod_id: ModuleId, specs: Vec<String>) {
        self.module_spec_deps.insert(mod_id, specs);
        self.accumulated_delta_modules.insert(mod_id, true);
        self.index_dirty.store(true, Ordering::Relaxed);
    }

    /// Computes a deterministic fingerprint over every module's path identity and full
    /// semantic signature (structs, enums, type aliases, traits, impls, effects, constants,
    /// function/extern/static signatures, trait impls, and generic templates) across
    /// `topo_order` (for specialization object cache keys).
    pub fn project_generic_templates_fingerprint(&self, topo_order: &[ModuleId]) -> Fingerprint {
        let mut h = Hasher128::new();
        h.write_usize(topo_order.len());
        for &mid in topo_order {
            match self.module_path_str(mid) {
                Some(p) => {
                    h.write_u8(1);
                    h.write_str(&p);
                }
                None => h.write_u8(0),
            }
            let sig_fp = if let Some(fp) = self.module_signature_fingerprint(mid) {
                fp
            } else {
                self.ensure_module_signature_loaded(mid);
                self.module_signatures
                    .get_cloned(mid)
                    .map(|sig| fingerprint_module_signature(&sig))
                    .unwrap_or(Fingerprint::ZERO)
            };
            h.write_fingerprint(sig_fp);
        }
        h.finish()
    }

    /// Builds a cross-module `ExternalLoweringEnv` purely from cached `CachedModuleSignature`s
    /// (plus the builtin `Option`/`Result` prelude) without re-parsing green modules.
    pub fn build_external_lowering_env(
        &self,
        topo_order: &[ModuleId],
    ) -> ichor_typeck::ExternalLoweringEnv {
        let mut ext = ichor_typeck::ExternalLoweringEnv::default();

        // 0. Builtin prelude (Option<T>, Result<T, E>)
        let mut prelude_items = Vec::new();
        inject_builtin_prelude_items(&mut prelude_items);
        for item in prelude_items {
            if let Item::Enum(e) = item {
                ext.user_defined_types.insert(e.name.clone());
                let vnames: HashSet<String> = e.variants.iter().map(|v| v.name.clone()).collect();
                ext.generic_enum_variants.insert(e.name.clone(), vnames);
                ext.generic_enums.insert(e.name.clone(), e);
            }
        }

        // 1. Populate from cached module signatures
        for &mid in topo_order {
            self.ensure_module_signature_loaded(mid);
            let Some(sig) = self.module_signatures.get_cloned(mid) else {
                continue;
            };
            for s in &sig.structs {
                ext.user_defined_types.insert(s.name.clone());
                if !s.generics.is_empty() {
                    ext.generic_structs.insert(s.name.clone(), s.clone());
                } else {
                    ext.concrete_structs.insert(s.name.clone(), s.clone());
                    ext.struct_field_defs.insert(
                        s.name.clone(),
                        s.fields
                            .iter()
                            .map(|f| (f.name.clone(), f.ty.clone()))
                            .collect(),
                    );
                }
            }
            for e in &sig.enums {
                ext.user_defined_types.insert(e.name.clone());
                let vnames: HashSet<String> = e.variants.iter().map(|v| v.name.clone()).collect();
                if !e.generics.is_empty() {
                    ext.generic_enum_variants.insert(e.name.clone(), vnames);
                    ext.generic_enums.insert(e.name.clone(), e.clone());
                } else {
                    for v in &e.variants {
                        if let VariantKind::Tuple(ref ts) = v.kind {
                            ext.enum_variant_payloads
                                .insert((e.name.clone(), v.name.clone()), ts.clone());
                        }
                    }
                    ext.enum_variants.insert(e.name.clone(), vnames);
                }
            }
            for ta in &sig.type_aliases {
                ext.type_aliases.insert(ta.name.clone(), ta.clone());
            }
            for t in &sig.traits {
                let tdef = TraitDef {
                    visibility: Visibility::Private,
                    name: t.name.clone(),
                    generics: t.generics.clone(),
                    supertraits: t.supertraits.clone(),
                    assoc_types: t.assoc_types.clone(),
                    methods: t
                        .methods
                        .iter()
                        .map(|m| TraitMethod {
                            sig: m.sig.clone(),
                            default_body: None,
                            span: m.span,
                        })
                        .collect(),
                    span: t.span,
                };
                ext.traits.entry(t.name.clone()).or_insert(tdef);
            }
            for ef in &sig.effects {
                ext.effects.insert(ef.name.clone(), ef.clone());
            }
            for f in &sig.fn_sigs {
                ext.fn_param_types.insert(
                    f.name.clone(),
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                );
                if let Some(ref rt) = f.return_type {
                    ext.fn_ret_types.insert(f.name.clone(), rt.clone());
                }
            }
            for f in &sig.extern_fns {
                ext.fn_param_types.insert(
                    f.name.clone(),
                    f.params.iter().map(|p| p.ty.clone()).collect(),
                );
                if let Some(ref rt) = f.return_type {
                    ext.fn_ret_types.insert(f.name.clone(), rt.clone());
                }
            }
            for imp in &sig.impls {
                if let Some(ref tr) = imp.trait_ref {
                    let tn = base_type_name_for_lowering(tr);
                    let base = base_type_name_for_lowering(&imp.target_type);
                    ext.implemented_traits.insert((base, tn));
                }
                if imp.generics.is_empty() {
                    let target_mangled = ichor_typeck::mangle_type_expr(&imp.target_type);
                    for m in &imp.methods {
                        let mangled = format!("{}__{}", target_mangled, m.name);
                        ext.fn_param_types.insert(
                            mangled.clone(),
                            m.params.iter().map(|p| p.ty.clone()).collect(),
                        );
                        if let Some(ref rt) = m.return_type {
                            ext.fn_ret_types.insert(mangled, rt.clone());
                        }
                    }
                }
            }
            // Parse only the cached generic template / default-body trait snippets
            for src_slice in &sig.generic_template_sources {
                let (toks, _) = ichor_lexer::lex_lossy(src_slice);
                let (tmpl_prog, _) = ichor_parser::parse_lossy_with_module_id(&toks, mid);
                for item in tmpl_prog.items {
                    match item {
                        Item::Function(f) if !f.generics.is_empty() => {
                            ext.generic_fns.insert(f.name.clone(), f);
                        }
                        Item::Impl(imp) if !imp.generics.is_empty() => {
                            ext.generic_impls.push(imp);
                        }
                        Item::Trait(t) => {
                            ext.traits.insert(t.name.clone(), t);
                        }
                        _ => {}
                    }
                }
            }
        }

        ext
    }

    /// Lowers a single module against `symbols` and checks both its module-owned items
    /// and any monomorphized specializations it instantiates.
    #[allow(clippy::too_many_arguments)]
    fn lower_and_check_module(
        &self,
        mod_id: ModuleId,
        topo_order: &[ModuleId],
        symbols: &ResolvedSymbols,
        file_str: &str,
        lex_us: Option<&AtomicU64>,
        parse_us: Option<&AtomicU64>,
        typeck_us: Option<&AtomicU64>,
        borrowck_us: Option<&AtomicU64>,
    ) -> (Option<Arc<LoweredModuleCodegen>>, Vec<Diagnostic>) {
        let Some(prog) = self.ensure_parsed_ast(mod_id, lex_us, parse_us) else {
            return (None, Vec::new());
        };

        let t_tc = Instant::now();
        let ext = self.build_external_lowering_env(topo_order);
        let lowered = ichor_typeck::lower_module_with_env(&prog, mod_id, &ext);

        let mut diags: Vec<Diagnostic> = lowered
            .errors
            .into_iter()
            .map(|d| d.with_file(file_str.to_string()))
            .collect();

        let mut typed = symbols.typed.clone();
        let mut env = symbols.env.clone();
        let mut param_modes = symbols.param_modes.clone();

        // Register newly synthesized items (monomorphized structs/enums/fns, lifted closures,
        // flattened inline mod items, concrete impl methods) into local typed/env/param_modes.
        let all_lowered_items: Vec<&Item> = lowered
            .module_program
            .items
            .iter()
            .chain(lowered.specializations.iter())
            .collect();

        // Pass 1: register new struct/enum/type-alias names
        for item in &all_lowered_items {
            match item {
                Item::Struct(s) if s.generics.is_empty() => {
                    typed
                        .structs
                        .entry(s.name.clone())
                        .or_insert_with(|| StructInfo {
                            name: s.name.clone(),
                            attrs: s.attrs.clone(),
                            fields: Vec::new(),
                            field_spans: HashMap::new(),
                            span: s.span,
                        });
                    if matches!(s.kind, StructKind::Tuple(_)) {
                        env.struct_is_tuple.insert(s.name.clone(), true);
                    }
                }
                Item::Enum(e) if e.generics.is_empty() => {
                    env.enums.entry(e.name.clone()).or_insert_with(|| EnumInfo {
                        name: e.name.clone(),
                        generics: Vec::new(),
                        variants: Vec::new(),
                        span: e.span,
                    });
                }
                _ => {}
            }
        }

        // Pass 2: resolve fields/variants for newly added structs/enums
        for item in &all_lowered_items {
            match item {
                Item::Struct(s) if s.generics.is_empty() => {
                    let needs_fields = typed
                        .structs
                        .get(&s.name)
                        .is_some_and(|info| info.fields.is_empty() && (!s.fields.is_empty() || matches!(&s.kind, StructKind::Tuple(ts) if !ts.is_empty())));
                    if needs_fields {
                        let mut resolved_fields = Vec::new();
                        let mut field_spans = HashMap::new();
                        if let StructKind::Tuple(tys) = &s.kind {
                            for (i, t) in tys.iter().enumerate() {
                                let fname = i.to_string();
                                field_spans.insert(fname.clone(), t.span);
                                match ichor_typeck::resolve_type_expr_in_ctx(
                                    t,
                                    &typed.structs,
                                    &env,
                                    &[],
                                    None,
                                    None,
                                ) {
                                    Ok(ty) => resolved_fields.push((fname, ty)),
                                    Err(e) => diags.push(e.with_file(file_str.to_string())),
                                }
                            }
                        } else {
                            for field in &s.fields {
                                field_spans.insert(field.name.clone(), field.span);
                                match ichor_typeck::resolve_type_expr_in_ctx(
                                    &field.ty,
                                    &typed.structs,
                                    &env,
                                    &[],
                                    None,
                                    None,
                                ) {
                                    Ok(ty) => resolved_fields.push((field.name.clone(), ty)),
                                    Err(e) => diags.push(e.with_file(file_str.to_string())),
                                }
                            }
                        }
                        if let Some(info) = typed.structs.get_mut(&s.name) {
                            info.fields = resolved_fields;
                            info.field_spans = field_spans;
                        }
                    }
                }
                Item::Enum(e) if e.generics.is_empty() => {
                    let needs_variants = env
                        .enums
                        .get(&e.name)
                        .is_some_and(|info| info.variants.is_empty() && !e.variants.is_empty());
                    if needs_variants {
                        let mut variants = Vec::new();
                        for (tag_idx, v) in e.variants.iter().enumerate() {
                            match &v.kind {
                                VariantKind::Unit => variants.push(EnumVariantInfo {
                                    name: v.name.clone(),
                                    tag: tag_idx as i64,
                                    fields: Vec::new(),
                                    tuple_fields: Vec::new(),
                                    struct_fields: Vec::new(),
                                    is_struct: false,
                                    is_tuple: false,
                                }),
                                VariantKind::Tuple(tys) => {
                                    let mut fields = Vec::new();
                                    let mut named_fields = Vec::new();
                                    for (fi, t) in tys.iter().enumerate() {
                                        match ichor_typeck::resolve_type_expr_in_ctx(
                                            t,
                                            &typed.structs,
                                            &env,
                                            &[],
                                            None,
                                            None,
                                        ) {
                                            Ok(rt) => {
                                                named_fields.push((format!("_{}", fi), rt.clone()));
                                                fields.push(rt);
                                            }
                                            Err(err) => {
                                                diags.push(err.with_file(file_str.to_string()));
                                                named_fields.push((format!("_{}", fi), Type::Error));
                                                fields.push(Type::Error);
                                            }
                                        }
                                    }
                                    variants.push(EnumVariantInfo {
                                        name: v.name.clone(),
                                        tag: tag_idx as i64,
                                        fields: named_fields,
                                        tuple_fields: fields,
                                        struct_fields: Vec::new(),
                                        is_struct: false,
                                        is_tuple: true,
                                    });
                                }
                                VariantKind::Struct(fs) => {
                                    let mut fields = Vec::new();
                                    for f in fs {
                                        match ichor_typeck::resolve_type_expr_in_ctx(
                                            &f.ty,
                                            &typed.structs,
                                            &env,
                                            &[],
                                            None,
                                            None,
                                        ) {
                                            Ok(rt) => fields.push((f.name.clone(), rt)),
                                            Err(err) => {
                                                diags.push(err.with_file(file_str.to_string()));
                                                fields.push((f.name.clone(), Type::Error));
                                            }
                                        }
                                    }
                                    variants.push(EnumVariantInfo {
                                        name: v.name.clone(),
                                        tag: tag_idx as i64,
                                        fields: fields.clone(),
                                        tuple_fields: Vec::new(),
                                        struct_fields: fields,
                                        is_struct: true,
                                        is_tuple: false,
                                    });
                                }
                            }
                        }
                        if let Some(info) = env.enums.get_mut(&e.name) {
                            info.variants = variants;
                        }
                    }
                }
                _ => {}
            }
        }
        typed.enums = env.enums.clone();

        // Pass 3: register newly synthesized function signatures
        for item in &all_lowered_items {
            if let Item::Function(f) = item {
                if !f.generics.is_empty() {
                    continue;
                }
                let mut params = Vec::with_capacity(f.params.len());
                let mut modes = Vec::with_capacity(f.params.len());
                for p in &f.params {
                    let ty = ichor_typeck::resolve_type_expr_in_ctx(
                        &p.ty,
                        &typed.structs,
                        &env,
                        &[],
                        None,
                        None,
                    )
                    .unwrap_or(Type::Error);
                    params.push((p.name.clone(), p.mutable, ty));
                    modes.push(p.mode);
                }
                let mut return_type = match &f.return_type {
                    Some(rt) => ichor_typeck::resolve_type_expr_in_ctx(
                        rt,
                        &typed.structs,
                        &env,
                        &[],
                        None,
                        None,
                    )
                    .unwrap_or(Type::Error),
                    None => Type::Unit,
                };
                if !f.fails.is_empty() {
                    let mut fail_tys = Vec::new();
                    for ft in &f.fails {
                        if let Ok(ty) = ichor_typeck::resolve_type_expr_in_ctx(
                            ft,
                            &typed.structs,
                            &env,
                            &[],
                            None,
                            None,
                        ) {
                            fail_tys.push(ty);
                        }
                    }
                    let canonical = ichor_typeck::canonicalize_fail_types(&fail_tys);
                    if !canonical.is_empty() {
                        return_type = ichor_typeck::synthesize_fails_result_enum(
                            &return_type,
                            &canonical,
                            &mut env.enums,
                            &mut env.fails_result_enums,
                            f.span,
                        );
                    }
                    env.fn_fails.insert(f.name.clone(), canonical);
                }
                if !f.needs.is_empty() {
                    env.fn_needs.insert(
                        f.name.clone(),
                        f.needs.iter().filter_map(|p| p.last().cloned()).collect(),
                    );
                }
                let fn_sig = FnSig {
                    name: f.name.clone(),
                    params,
                    return_type,
                    span: f.span,
                    is_unsafe: f.is_unsafe,
                    is_async: f.is_async,
                    is_extern: false,
                    extern_abi: None,
                    multiversion: None,
                    fast_math: false,
                };
                if let Some((type_name, method_name)) = f.name.rsplit_once("__") {
                    if typed.structs.contains_key(type_name) || env.enums.contains_key(type_name) {
                        env.impl_methods
                            .insert((type_name.to_string(), method_name.to_string()), fn_sig.clone());
                    }
                }
                typed.functions.insert(f.name.clone(), fn_sig);
                param_modes.insert(f.name.clone(), modes);
            }
        }
        typed.enums = env.enums.clone();
        typed.fn_fails = env.fn_fails.clone();
        typed.fn_needs = env.fn_needs.clone();

        // Pre-lowering closure borrow check: closure lifting replaces `ExprKind::Closure`
        // with a capture environment struct, which would hide live-capture aliasing
        // conflicts (e.g. E0305) from borrowck if only lowered bodies were checked.
        fn block_contains_closure(block: &Block) -> bool {
            for stmt in &block.stmts {
                match &stmt.kind {
                    StmtKind::Let { init, .. }
                    | StmtKind::LetPat { init, .. }
                    | StmtKind::Expr(init)
                    | StmtKind::Return(Some(init))
                    | StmtKind::BreakVal(Some(init)) => {
                        if expr_contains_closure(init) {
                            return true;
                        }
                    }
                    StmtKind::Assign { target, value } => {
                        if expr_contains_closure(target) || expr_contains_closure(value) {
                            return true;
                        }
                    }
                    StmtKind::If {
                        cond,
                        then_block,
                        else_block,
                    } => {
                        if expr_contains_closure(cond)
                            || block_contains_closure(then_block)
                            || else_block.as_ref().is_some_and(block_contains_closure)
                        {
                            return true;
                        }
                    }
                    StmtKind::While { cond, body } => {
                        if expr_contains_closure(cond) || block_contains_closure(body) {
                            return true;
                        }
                    }
                    StmtKind::Loop { body } | StmtKind::Scope { body } => {
                        if block_contains_closure(body) {
                            return true;
                        }
                    }
                    StmtKind::For { iter, body, .. } => {
                        if expr_contains_closure(iter) || block_contains_closure(body) {
                            return true;
                        }
                    }
                    StmtKind::Return(None)
                    | StmtKind::Break
                    | StmtKind::BreakVal(None)
                    | StmtKind::Continue
                    | StmtKind::Error => {}
                }
            }
            block
                .tail_expr
                .as_ref()
                .is_some_and(|e| expr_contains_closure(e))
        }
        fn expr_contains_closure(expr: &Expr) -> bool {
            match &expr.kind {
                ExprKind::Closure { .. } => true,
                ExprKind::Binary { lhs, rhs, .. } => {
                    expr_contains_closure(lhs) || expr_contains_closure(rhs)
                }
                ExprKind::Unary { expr: operand, .. }
                | ExprKind::Cast { expr: operand, .. }
                | ExprKind::Borrow { expr: operand, .. }
                | ExprKind::Move(operand)
                | ExprKind::MutArg(operand)
                | ExprKind::Deref(operand)
                | ExprKind::FieldAccess { base: operand, .. }
                | ExprKind::TupleIndex { base: operand, .. }
                | ExprKind::TryOp(operand)
                | ExprKind::Await(operand) => expr_contains_closure(operand),
                ExprKind::Call { args, .. }
                | ExprKind::PathCall { args, .. }
                | ExprKind::SimdAssociatedCall { args, .. } => {
                    args.iter().any(expr_contains_closure)
                }
                ExprKind::CallExpr { callee, args } => {
                    expr_contains_closure(callee) || args.iter().any(expr_contains_closure)
                }
                ExprKind::MethodCall { receiver, args, .. } => {
                    expr_contains_closure(receiver) || args.iter().any(expr_contains_closure)
                }
                ExprKind::Index { base, index } => {
                    expr_contains_closure(base) || expr_contains_closure(index)
                }
                ExprKind::StructLit { fields, .. } => {
                    fields.iter().any(|(_, v)| expr_contains_closure(v))
                }
                ExprKind::EnumVariant { fields, .. } => match fields {
                    EnumVariantInit::Unit => false,
                    EnumVariantInit::Tuple(es) => es.iter().any(expr_contains_closure),
                    EnumVariantInit::Struct(fs) => {
                        fs.iter().any(|(_, e)| expr_contains_closure(e))
                    }
                },
                ExprKind::ArrayLit(elems) | ExprKind::Tuple(elems) => {
                    elems.iter().any(expr_contains_closure)
                }
                ExprKind::ArrayRepeat { value, .. } => expr_contains_closure(value),
                ExprKind::Range { start, end, .. } => {
                    expr_contains_closure(start) || expr_contains_closure(end)
                }
                ExprKind::IfExpr {
                    cond,
                    then_block,
                    else_branch,
                } => {
                    expr_contains_closure(cond)
                        || block_contains_closure(then_block)
                        || else_branch
                            .as_deref()
                            .is_some_and(expr_contains_closure)
                }
                ExprKind::Match { scrutinee, arms } => {
                    expr_contains_closure(scrutinee)
                        || arms.iter().any(|a| {
                            a.guard.as_ref().is_some_and(expr_contains_closure)
                                || expr_contains_closure(&a.body)
                        })
                }
                ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) | ExprKind::LoopExpr(b) => {
                    block_contains_closure(b)
                }
                ExprKind::TryCatch {
                    try_block,
                    catch_block,
                    ..
                } => block_contains_closure(try_block) || block_contains_closure(catch_block),
                ExprKind::Provide { bindings, body } => {
                    bindings.iter().any(|(_, e)| expr_contains_closure(e))
                        || block_contains_closure(body)
                }
                ExprKind::StringInterp { exprs, .. } => exprs.iter().any(expr_contains_closure),
                ExprKind::IntLit(_)
                | ExprKind::FloatLit(_)
                | ExprKind::BoolLit(_)
                | ExprKind::CharLit(_)
                | ExprKind::StringLit(_)
                | ExprKind::UnitLit
                | ExprKind::Ident(_)
                | ExprKind::PathExpr(_)
                | ExprKind::Error => false,
            }
        }
        fn collect_unlowered_closure_fns<'a>(items: &'a [Item], out: &mut Vec<&'a FnDef>) {
            for item in items {
                match item {
                    Item::Function(f) if f.generics.is_empty() && block_contains_closure(&f.body) => {
                        out.push(f);
                    }
                    Item::Impl(imp) if imp.generics.is_empty() => {
                        for m in &imp.methods {
                            if m.generics.is_empty() && block_contains_closure(&m.body) {
                                out.push(m);
                            }
                        }
                    }
                    Item::Mod(m) => {
                        if let Some(sub) = &m.items {
                            collect_unlowered_closure_fns(sub, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        let mut unlowered_closure_fns = Vec::new();
        collect_unlowered_closure_fns(&prog.items, &mut unlowered_closure_fns);
        for f in unlowered_closure_fns {
            let res = ichor_typeck::check_single_fn_full(
                f,
                &typed.structs,
                &typed.functions,
                &typed.statics,
                &typed.trait_impls,
                &env,
            );
            let t_bc = Instant::now();
            let bc_errs = ichor_borrowck::check_single_fn_borrows_with_expr_types_and_receivers(
                f,
                &typed,
                &res.expr_types,
                &res.method_receiver_modes,
                Some(&param_modes),
            );
            if let Some(b) = borrowck_us {
                b.fetch_add(t_bc.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            for d in bc_errs {
                let d = d.with_file(file_str.to_string());
                if !diags
                    .iter()
                    .any(|e| e.code == d.code && e.span == d.span && e.message == d.message)
                {
                    diags.push(d);
                }
            }
        }

        // Pass 4: typecheck + borrowcheck module-owned items
        let parsed_modules: Vec<Arc<Program>> = topo_order
            .iter()
            .filter_map(|&mid| self.ensure_parsed_ast(mid, lex_us, parse_us))
            .collect();
        let mut const_inits: HashMap<String, &Expr> = HashMap::new();
        for mp in &parsed_modules {
            collect_const_inits_from_items(&mp.items, &mut const_inits);
        }
        collect_const_inits_from_items(&lowered.module_program.items, &mut const_inits);
        let mut evaluated_statics: Vec<(String, ichor_typeck::ConstValue)> = Vec::new();

        for item in &lowered.module_program.items {
            match item {
                Item::Function(f) if f.generics.is_empty() => {
                    let res = ichor_typeck::check_single_fn_full(
                        f,
                        &typed.structs,
                        &typed.functions,
                        &typed.statics,
                        &typed.trait_impls,
                        &env,
                    );
                    let t_bc = Instant::now();
                    let bc_errs =
                        ichor_borrowck::check_single_fn_borrows_with_expr_types_and_receivers(
                            f,
                            &typed,
                            &res.expr_types,
                            &res.method_receiver_modes,
                            Some(&param_modes),
                        );
                    if let Some(b) = borrowck_us {
                        b.fetch_add(t_bc.elapsed().as_micros() as u64, Ordering::Relaxed);
                    }
                    typed.expr_types.extend(res.expr_types);
                    typed.pattern_binding_types.extend(res.pattern_binding_types);
                    typed.method_resolutions.extend(res.method_resolutions);
                    typed.method_receiver_modes.extend(res.method_receiver_modes);
                    for d in res.errors.into_iter().chain(bc_errs) {
                        diags.push(d.with_file(file_str.to_string()));
                    }
                }
                Item::Static(st) => {
                    let (et, val, errs) = ichor_typeck::check_single_static_with_env_and_consts(
                        st,
                        &typed.structs,
                        &typed.functions,
                        &typed.statics,
                        &typed.trait_impls,
                        &env,
                        &const_inits,
                    );
                    typed.expr_types.extend(et);
                    if let Some(v) = val {
                        evaluated_statics.push((st.name.clone(), v));
                    }
                    for d in errs {
                        diags.push(d.with_file(file_str.to_string()));
                    }
                }
                Item::Const(c) => {
                    let (et, val, errs) = ichor_typeck::check_single_const_with_env_and_consts(
                        c,
                        &typed.structs,
                        &typed.functions,
                        &typed.statics,
                        &typed.trait_impls,
                        &env,
                        &const_inits,
                    );
                    typed.expr_types.extend(et);
                    if let Some(v) = val {
                        evaluated_statics.push((c.name.clone(), v));
                    }
                    for d in errs {
                        diags.push(d.with_file(file_str.to_string()));
                    }
                }
                _ => {}
            }
        }
        for (name, val) in evaluated_statics {
            if let Some(info) = typed.statics.get_mut(&name) {
                info.init_value = Some(val);
            }
        }

        // Pass 5: typecheck + borrowcheck monomorphized specializations (isolated maps per spec)
        let mut spec_expr_types: HashMap<String, HashMap<(ModuleId, LocalExprId), Type>> =
            HashMap::new();
        let mut spec_pattern_binding_types: HashMap<String, HashMap<(Span, String), Type>> =
            HashMap::new();
        let mut spec_method_resolutions: HashMap<String, MethodResolutionsMap> = HashMap::new();
        for item in &lowered.specializations {
            if let Item::Function(f) = item {
                if !f.generics.is_empty() {
                    continue;
                }
                let res = ichor_typeck::check_single_fn_full(
                    f,
                    &typed.structs,
                    &typed.functions,
                    &typed.statics,
                    &typed.trait_impls,
                    &env,
                );
                let t_bc = Instant::now();
                let bc_errs =
                    ichor_borrowck::check_single_fn_borrows_with_expr_types_and_receivers(
                        f,
                        &typed,
                        &res.expr_types,
                        &res.method_receiver_modes,
                        Some(&param_modes),
                    );
                if let Some(b) = borrowck_us {
                    b.fetch_add(t_bc.elapsed().as_micros() as u64, Ordering::Relaxed);
                }
                spec_expr_types.insert(f.name.clone(), res.expr_types);
                spec_pattern_binding_types.insert(f.name.clone(), res.pattern_binding_types);
                spec_method_resolutions.insert(f.name.clone(), res.method_resolutions);
                for d in res.errors.into_iter().chain(bc_errs) {
                    diags.push(d.with_file(file_str.to_string()));
                }
            }
        }

        if let Some(t) = typeck_us {
            t.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);
        }

        let codegen = Arc::new(LoweredModuleCodegen {
            module_program: lowered.module_program,
            specializations: lowered.specializations,
            typed,
            spec_expr_types,
            spec_pattern_binding_types,
            spec_method_resolutions,
        });
        (Some(codegen), diags)
    }

    /// Returns lowered codegen artifacts for `mod_id` (reusing the in-memory result from
    /// `check_project` when available, or lazily lowering ONLY `mod_id` against cached signatures).
    pub fn lower_module_for_codegen(
        &self,
        mod_id: ModuleId,
        topo_order: &[ModuleId],
    ) -> Option<Arc<LoweredModuleCodegen>> {
        if let Some(cached) = self.lowered_modules.get_cloned(mod_id) {
            return Some(cached);
        }
        let (paths, sigs) = self.snapshot_paths_and_sigs(topo_order);
        let (resolved, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
        let file_str = self.module_path(mod_id);
        let (codegen, _) = self.lower_and_check_module(
            mod_id,
            topo_order,
            &resolved,
            &file_str,
            None,
            None,
            None,
            None,
        );
        if let Some(ref cg) = codegen {
            let spec_names: Vec<String> = cg
                .specializations
                .iter()
                .filter_map(|item| match item {
                    Item::Function(f) => Some(f.name.clone()),
                    _ => None,
                })
                .collect();
            self.module_spec_deps.insert(mod_id, spec_names);
            self.accumulated_delta_modules.insert(mod_id, true);
            self.index_dirty.store(true, Ordering::Relaxed);
            self.lowered_modules.insert(mod_id, Arc::clone(cg));
        }
        codegen
    }

    /// Builds a merged whole-program AST from `topo_order` (for rare whole-program codegen
    /// fallbacks such as `extern`, `static`, `async fn`, or algebraic effects) without
    /// re-running import discovery.
    pub fn build_merged_program_for_fallback(&self, topo_order: &[ModuleId]) -> Program {
        let mut merged_items = Vec::new();
        for &mid in topo_order {
            if let Some(prog) = self.ensure_parsed_ast(mid, None, None) {
                for item in &prog.items {
                    match item {
                        Item::Import(_) => {}
                        Item::Mod(m) if m.items.is_none() => {}
                        other => merged_items.push(other.clone()),
                    }
                }
            }
        }
        inject_builtin_prelude_items(&mut merged_items);
        Program {
            items: merged_items,
        }
    }

    /// Returns the cached `CachedModuleSignature` (including `CachedCapabilitySummary`) for `mod_id`,
    /// without parsing the module from disk (lazily loading the module signature and deferred
    /// capability summary from the shard if needed).
    pub fn module_signature(&self, mod_id: ModuleId) -> Option<CachedModuleSignature> {
        self.ensure_module_signature_loaded(mod_id);
        self.ensure_module_cap_summary_loaded(mod_id);
        self.module_signatures.get_cloned(mod_id)
    }

    fn snapshot_paths_and_sigs(
        &self,
        topo_order: &[ModuleId],
    ) -> (HashMap<ModuleId, String>, HashMap<ModuleId, CachedModuleSignature>) {
        let mut paths = HashMap::with_capacity(topo_order.len());
        let mut sigs = HashMap::with_capacity(topo_order.len());
        for &mid in topo_order {
            self.ensure_module_signature_loaded(mid);
            if let Some(p) = self.id_to_path.get_cloned(mid) {
                paths.insert(mid, p);
            }
            if let Some(s) = self.module_signatures.get_cloned(mid) {
                sigs.insert(mid, s);
            }
        }
        (paths, sigs)
    }

    /// Reconstructs the resolved global `TypedProgram` symbol skeleton (structs, function
    /// signatures, statics, trait impls) from cached module signatures without re-parsing files.
    pub fn build_resolved_symbols(&self, topo_order: &[ModuleId]) -> TypedProgram {
        let (paths, sigs) = self.snapshot_paths_and_sigs(topo_order);
        self.resolve_symbols_calls.fetch_add(1, Ordering::Relaxed);
        let (resolved, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
        resolved.typed
    }

    /// Collects the per-expression type map for all functions in `mod_id`, reusing any
    /// `expr_types` already computed during `check_project` and lazily typechecking green
    /// functions only if their `.o` needs to be regenerated.
    pub fn populate_module_static_inits(
        &self,
        mod_id: ModuleId,
        topo_order: &[ModuleId],
        statics: &mut HashMap<String, StaticInfo>,
    ) {
        let Some(prog) = self.ensure_parsed_ast(mod_id, None, None) else {
            return;
        };
        let has_statics_or_consts = prog
            .items
            .iter()
            .any(|it| matches!(it, Item::Static(_) | Item::Const(_)));
        if !has_statics_or_consts {
            return;
        }
        let parsed_modules: Vec<Arc<Program>> = topo_order
            .iter()
            .filter_map(|&mid| self.ensure_parsed_ast(mid, None, None))
            .collect();
        let mut const_inits: HashMap<String, &Expr> = HashMap::new();
        for mp in &parsed_modules {
            collect_const_inits_from_items(&mp.items, &mut const_inits);
        }
        collect_const_inits_from_items(&prog.items, &mut const_inits);
        let mut evaluated: Vec<(String, ichor_typeck::ConstValue)> = Vec::new();
        for item in &prog.items {
            match item {
                Item::Static(st) => {
                    if let Some(info) = statics.get(&st.name) {
                        let mut visiting = HashSet::new();
                        if let Ok(val) = ichor_typeck::eval_const_expr(
                            &st.init,
                            &info.ty,
                            statics,
                            &const_inits,
                            &mut visiting,
                        ) {
                            evaluated.push((st.name.clone(), val));
                        }
                    }
                }
                Item::Const(c) => {
                    if let Some(info) = statics.get(&c.name) {
                        let mut visiting = HashSet::new();
                        visiting.insert(c.name.clone());
                        if let Ok(val) = ichor_typeck::eval_const_expr(
                            &c.init,
                            &info.ty,
                            statics,
                            &const_inits,
                            &mut visiting,
                        ) {
                            evaluated.push((c.name.clone(), val));
                        }
                    }
                }
                _ => {}
            }
        }
        for (name, val) in evaluated {
            if let Some(info) = statics.get_mut(&name) {
                info.init_value = Some(val);
            }
        }
    }

    pub fn collect_module_expr_types(
        &self,
        mod_id: ModuleId,
        typed: &TypedProgram,
    ) -> HashMap<(ModuleId, LocalExprId), Type> {
        let mut combined = HashMap::new();
        let Some(prog) = self.ensure_parsed_ast(mod_id, None, None) else {
            return combined;
        };
        let mut missing: Vec<&FnDef> = Vec::new();
        for item in &prog.items {
            if let Item::Function(f) = item {
                let key = (mod_id, f.name.clone());
                let found = self.fn_expr_types.with_val(&key, |et| {
                    combined.extend(et.iter().map(|(&k, v)| (k, v.clone())));
                });
                if found.is_none() {
                    missing.push(f);
                }
            }
        }
        let env_opt: Option<TypeEnv> = if !missing.is_empty() {
            Some(TypeEnv {
                enums: typed.enums.clone(),
                effects: typed.effects.clone(),
                effect_impls: typed.effect_impls.clone(),
                fn_needs: typed.fn_needs.clone(),
                fn_fails: typed.fn_fails.clone(),
                fails_result_enums: typed.fails_result_enums.clone(),
                ..Default::default()
            })
        } else {
            None
        };
        for f in missing {
            let (et, _) = if let Some(ref env) = env_opt {
                ichor_typeck::check_single_fn_with_env(
                    f,
                    &typed.structs,
                    &typed.functions,
                    &typed.statics,
                    &typed.trait_impls,
                    env,
                )
            } else {
                ichor_typeck::check_single_fn(
                    f,
                    &typed.structs,
                    &typed.functions,
                    &typed.statics,
                    &typed.trait_impls,
                )
            };
            combined.extend(et);
        }
        combined
    }

    /// Returns `true` if any module in `topo_order` declares `extern` functions, `static` items,
    /// or `async fn` items (which require whole-program C backend or async state-machine lowering).
    pub fn has_non_cranelift_signatures(&self, topo_order: &[ModuleId]) -> bool {
        for &mid in topo_order {
            let is_non_clif = self
                .module_has_non_cranelift_sig
                .get_cloned(mid)
                .or_else(|| {
                    self.module_signatures.with_val(mid, |sig| {
                        !sig.extern_fns.is_empty()
                            || !sig.statics.is_empty()
                            || sig.fn_sigs.iter().any(|f| f.is_async)
                    })
                })
                .unwrap_or(false);
            if is_non_clif {
                return true;
            }
        }
        false
    }

    fn intern_module(&self, path: &Path) -> (ModuleId, String) {
        let (_, key_str) = canonical_path_str(path);
        if let Some(id) = self.path_to_id.with_val(&key_str, |&id| id) {
            return (id, key_str);
        }
        let mut p2i = self.path_to_id.shard(&key_str).write().unwrap();
        if let Some(&id) = p2i.get(&key_str) {
            return (id, key_str);
        }
        let id = ModuleId(self.next_module_id.fetch_add(1, Ordering::SeqCst) as u32);
        p2i.insert(key_str.clone(), id);
        drop(p2i);
        self.id_to_path.insert(id, key_str.clone());
        self.accumulated_delta_modules.insert(id, true);
        self.index_dirty.store(true, Ordering::Relaxed);
        (id, key_str)
    }

    fn module_path(&self, id: ModuleId) -> String {
        self.id_to_path.get_cloned(id).unwrap_or_default()
    }

    /// Probes `FileSource(mod_id)` (using the nanosecond `(mtime, size)` fast path when no
    /// overlay is active and `mtime` is at least 1s older than `build_start`) and attempts to
    /// mark `ModuleImports(mod_id)` green without lexing or parsing.
    ///
    /// Returns `Ok(Ok(imports))` on a green hit, or `Ok(Err((source_opt, src_fp)))` when the
    /// module is red and needs `execute_module_parse_and_imports`.
    #[allow(clippy::type_complexity)]
    fn probe_module_source_and_try_green(
        &self,
        mod_id: ModuleId,
        build_start: SystemTime,
    ) -> Result<Result<Vec<ModuleId>, (Option<String>, Fingerprint)>, QueryCycleError> {
        let file_str = self.module_path(mod_id);
        let file_path = PathBuf::from(&file_str);

        // 1. Input query: FileSource(mod_id)
        let has_overlay = self.has_source_overlay(&file_path);
        let (source_opt, src_fp) = if !has_overlay && validate_ichor_extension(&file_path).is_ok() {
            // Fast path: check nanosecond-precision (mtime, size) before reading or hashing disk bytes.
            // Guard against same-second races by requiring mtime to be >= 1s older than build_start.
            let disk_meta_opt = std::fs::metadata(&file_path)
                .ok()
                .and_then(|m| CachedFileMeta::from_metadata(&m));
            let fast_hit_fp = disk_meta_opt.and_then(|cur_meta| {
                let cached_meta = self.module_file_meta.get_cloned(mod_id)?;
                if cached_meta != cur_meta {
                    return None;
                }
                let mtime = cur_meta.modified_system_time()?;
                let age = build_start.duration_since(mtime).ok()?;
                if age < Duration::from_secs(1) {
                    return None;
                }
                let prev_memo = self.runtime.get_memo(&QueryKey::FileSource(mod_id))?;
                if !prev_memo.diagnostics.is_empty() {
                    return None;
                }
                Some(prev_memo.value_fingerprint)
            });

            if let Some(prev_fp) = fast_hit_fp {
                let (_changed_at, _unchanged) =
                    self.runtime
                        .set_file_source_fingerprint(mod_id, prev_fp, Vec::new());
                (None, prev_fp)
            } else {
                match self.read_source(&file_path) {
                    Ok(src) => {
                        let fp = fingerprint_bytes(src.as_bytes());
                        let (_changed_at, _unchanged) =
                            self.runtime
                                .set_file_source_fingerprint(mod_id, fp, Vec::new());
                        if let Some(cur_meta) = disk_meta_opt {
                            if self.module_file_meta.get_cloned(mod_id) != Some(cur_meta) {
                                self.module_file_meta.insert(mod_id, cur_meta);
                                self.accumulated_delta_modules.insert(mod_id, true);
                                self.index_dirty.store(true, Ordering::Relaxed);
                            }
                        }
                        (Some(src), fp)
                    }
                    Err(err_msg) => {
                        self.module_file_meta.remove(mod_id);
                        let diag = Diagnostic::error("E0123", err_msg, Span::dummy())
                            .with_file(file_str.clone());
                        let fp = fingerprint_diagnostics(std::slice::from_ref(&diag));
                        let (_changed_at, _) =
                            self.runtime
                                .set_file_source_fingerprint(mod_id, fp, vec![diag]);
                        (None, fp)
                    }
                }
            }
        } else {
            if has_overlay {
                self.module_file_meta.remove(mod_id);
            }
            match validate_ichor_extension(&file_path).and_then(|()| self.read_source(&file_path)) {
                Ok(src) => {
                    let fp = fingerprint_bytes(src.as_bytes());
                    let (_changed_at, _unchanged) =
                        self.runtime
                            .set_file_source_fingerprint(mod_id, fp, Vec::new());
                    (Some(src), fp)
                }
                Err(err_msg) => {
                    let diag = Diagnostic::error("E0123", err_msg, Span::dummy())
                        .with_file(file_str.clone());
                    let fp = fingerprint_diagnostics(std::slice::from_ref(&diag));
                    let (_changed_at, _) =
                        self.runtime
                            .set_file_source_fingerprint(mod_id, fp, vec![diag]);
                    (None, fp)
                }
            }
        };

        // Helper to verify dependencies for LexModule / ParseModule / ModuleImports
        let verify_early_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            match dep {
                QueryKey::FileSource(m) => Ok(self
                    .runtime
                    .get_memo(&QueryKey::FileSource(*m))
                    .map(|memo| memo.changed_at)
                    .unwrap_or(self.runtime.current_revision())),
                QueryKey::LexModule(_) => {
                    if let Some(ch) = self.runtime.try_mark_green(dep, &|d| match d {
                        QueryKey::FileSource(fm) => Ok(self
                            .runtime
                            .get_memo(&QueryKey::FileSource(*fm))
                            .map(|memo| memo.changed_at)
                            .unwrap_or(self.runtime.current_revision())),
                        _ => Ok(self.runtime.current_revision()),
                    })? {
                        return Ok(ch);
                    }
                    Ok(self.runtime.current_revision())
                }
                QueryKey::ParseModule(_) => {
                    if let Some(ch) = self.runtime.try_mark_green(dep, &|d| match d {
                        QueryKey::LexModule(_) => {
                            if let Some(lch) = self.runtime.try_mark_green(d, &|fd| match fd {
                                QueryKey::FileSource(fm) => Ok(self
                                    .runtime
                                    .get_memo(&QueryKey::FileSource(*fm))
                                    .map(|memo| memo.changed_at)
                                    .unwrap_or(self.runtime.current_revision())),
                                _ => Ok(self.runtime.current_revision()),
                            })? {
                                Ok(lch)
                            } else {
                                Ok(self.runtime.current_revision())
                            }
                        }
                        _ => Ok(self.runtime.current_revision()),
                    })? {
                        return Ok(ch);
                    }
                    Ok(self.runtime.current_revision())
                }
                _ => Ok(self.runtime.current_revision()),
            }
        };

        // 2. Try to mark ModuleImports(mod_id) GREEN without lexing or parsing!
        if self
            .runtime
            .try_mark_green(&QueryKey::ModuleImports(mod_id), &verify_early_dep)?
            .is_some()
        {
            if let Some(cached_imps) = self.module_imports.get_cloned(mod_id) {
                return Ok(Ok(cached_imps));
            }
        }

        // If the fast path skipped reading source text, read it now since ModuleImports is RED.
        let source_opt = match source_opt {
            Some(s) => Some(s),
            None if validate_ichor_extension(&file_path).is_ok() => {
                self.read_source(&file_path).ok()
            }
            None => None,
        };
        Ok(Err((source_opt, src_fp)))
    }

    /// Executes RED `LexModule`, `ParseModule`, and `ModuleImports` for a single module.
    fn execute_module_parse_and_imports(
        &self,
        mod_id: ModuleId,
        source_opt: Option<String>,
        src_fp: Fingerprint,
        resolver: &ImportResolver<'_>,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
    ) -> Result<Vec<ModuleId>, QueryCycleError> {
        let file_str = self.module_path(mod_id);
        let file_path = PathBuf::from(&file_str);

        // Otherwise RED: execute LexModule -> ParseModule -> ModuleImports
        let Some(src) = source_opt else {
            let empty_fp = Fingerprint::ZERO;
            self.runtime.record_execution(
                QueryKey::LexModule(mod_id),
                empty_fp,
                vec![QueryKey::FileSource(mod_id)],
                Vec::new(),
                0,
            );
            self.runtime.record_execution(
                QueryKey::ParseModule(mod_id),
                empty_fp,
                vec![QueryKey::LexModule(mod_id)],
                Vec::new(),
                0,
            );
            self.runtime.record_execution(
                QueryKey::ModuleImports(mod_id),
                empty_fp,
                vec![QueryKey::ParseModule(mod_id)],
                Vec::new(),
                0,
            );
            self.module_imports.insert(mod_id, Vec::new());
            self.module_uses_normative.insert(mod_id, false);
            self.accumulated_delta_modules.insert(mod_id, true);
            self.index_dirty.store(true, Ordering::Relaxed);
            return Ok(Vec::new());
        };

        // LexModule(mod_id)
        let (tokens, lex_deps) = QueryRuntime::with_query_frame(QueryKey::LexModule(mod_id), || {
            QueryRuntime::record_dependency(QueryKey::FileSource(mod_id));
            let t = Instant::now();
            let (toks, errs) = ichor_lexer::lex_lossy(&src);
            lex_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
            let diags: Vec<Diagnostic> = errs
                .into_iter()
                .map(|d| d.with_file(file_str.clone()))
                .collect();
            Ok((toks, diags))
        })?;
        let (tokens, lex_diags) = tokens;
        let lex_fp = {
            let mut h = Hasher128::new();
            h.write_fingerprint(src_fp);
            h.write_usize(tokens.len());
            h.write_fingerprint(fingerprint_diagnostics(&lex_diags));
            h.finish()
        };
        self.runtime
            .record_execution(QueryKey::LexModule(mod_id), lex_fp, lex_deps, lex_diags, 0);

        // ParseModule(mod_id)
        let ((prog, parse_diags), parse_deps) =
            QueryRuntime::with_query_frame(QueryKey::ParseModule(mod_id), || {
                QueryRuntime::record_dependency(QueryKey::LexModule(mod_id));
                let t = Instant::now();
                let (prog, errs) = ichor_parser::parse_lossy_with_module_id(&tokens, mod_id);
                parse_us.fetch_add(t.elapsed().as_micros() as u64, Ordering::Relaxed);
                let diags: Vec<Diagnostic> = errs
                    .into_iter()
                    .map(|d| d.with_file(file_str.clone()))
                    .collect();
                Ok((prog, diags))
            })?;
        let parse_fp = {
            let mut h = Hasher128::new();
            h.write_fingerprint(lex_fp);
            h.write_usize(prog.items.len());
            h.write_fingerprint(fingerprint_diagnostics(&parse_diags));
            h.finish()
        };
        let prog_arc = Arc::new(prog);
        let is_normative = program_uses_normative_features(&prog_arc);
        self.module_uses_normative.insert(mod_id, is_normative);
        self.parsed_asts.insert(mod_id, Arc::clone(&prog_arc));
        self.runtime.record_execution(
            QueryKey::ParseModule(mod_id),
            parse_fp,
            parse_deps,
            parse_diags,
            0,
        );

        // ModuleImports(mod_id)
        let ((resolved_imports, import_diags), import_deps) =
            QueryRuntime::with_query_frame(QueryKey::ModuleImports(mod_id), || {
                QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));
                let mut imps = Vec::new();
                let mut diags = Vec::new();
                let mut has_ext_mod = false;
                for item in &prog_arc.items {
                    match item {
                        Item::Import(imp) => {
                            match resolver(&file_path, &imp.path, imp.span) {
                                Ok(target_path) => {
                                    let (target_id, _) = self.intern_module(&target_path);
                                    if !imps.contains(&target_id) {
                                        imps.push(target_id);
                                    }
                                }
                                Err(d) => {
                                    if !is_builtin_std_import(&imp.path, &imp.kind) {
                                        diags.push(d.with_file(file_str.clone()));
                                    }
                                }
                            }
                        }
                        Item::Mod(m) if m.items.is_none() => {
                            has_ext_mod = true;
                            let base_dir = file_path.parent().unwrap_or_else(|| Path::new("."));
                            let direct =
                                base_dir.join(format!("{}.{}", m.name, SOURCE_EXTENSION));
                            let nested = base_dir
                                .join(&m.name)
                                .join(format!("mod.{}", SOURCE_EXTENSION));
                            let resolved = if direct.is_file() {
                                Some(direct)
                            } else if nested.is_file() {
                                Some(nested)
                            } else {
                                let mod_seg = [m.name.clone()];
                                resolver(&file_path, &mod_seg, m.span).ok()
                            };
                            if let Some(target_path) = resolved {
                                let (target_id, _) = self.intern_module(&target_path);
                                self.mod_loaded.insert(target_id, m.name.clone());
                                if !imps.contains(&target_id) {
                                    imps.push(target_id);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                self.module_has_external_mod.insert(mod_id, has_ext_mod);
                Ok((imps, diags))
            })?;

        let imports_fp = {
            let mut h = Hasher128::new();
            h.write_usize(resolved_imports.len());
            for id in &resolved_imports {
                h.write_u32(id.0);
            }
            h.write_fingerprint(fingerprint_diagnostics(&import_diags));
            h.finish()
        };
        self.module_imports.insert(mod_id, resolved_imports.clone());
        self.accumulated_delta_modules.insert(mod_id, true);
        self.index_dirty.store(true, Ordering::Relaxed);
        self.runtime.record_execution(
            QueryKey::ModuleImports(mod_id),
            imports_fp,
            import_deps,
            import_diags,
            0,
        );

        Ok(resolved_imports)
    }

    /// Executes `FileSource`, `LexModule`, `ParseModule`, and `ModuleImports` for a single module
    /// using the red-green algorithm. Returns resolved imported `ModuleId`s.
    fn process_module_parse_and_imports(
        &self,
        mod_id: ModuleId,
        resolver: &ImportResolver<'_>,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
    ) -> Result<Vec<ModuleId>, QueryCycleError> {
        match self.probe_module_source_and_try_green(mod_id, SystemTime::now())? {
            Ok(imps) => Ok(imps),
            Err((source_opt, src_fp)) => self.execute_module_parse_and_imports(
                mod_id, source_opt, src_fp, resolver, lex_us, parse_us,
            ),
        }
    }

    /// Fast green check for `ModuleSignature(mod_id)`. Returns `Ok(true)` if green.
    fn try_mark_module_signature_green(&self, mod_id: ModuleId) -> Result<bool, QueryCycleError> {
        let key = QueryKey::ModuleSignature(mod_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };
        Ok(self.runtime.try_mark_green(&key, &verify_dep)?.is_some()
            && (self.module_signatures.contains_key(mod_id)
                || self.module_shard_summaries.contains_key(mod_id)))
    }

    /// Executes or verifies `ModuleSignature(mod_id)` with early cutoff on body-only edits.
    fn query_module_signature(&self, mod_id: ModuleId) -> Result<Revision, QueryCycleError> {
        let key = QueryKey::ModuleSignature(mod_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };

        if let Some(ch) = self.runtime.try_mark_green(&key, &verify_dep)? {
            if self.module_signatures.contains_key(mod_id)
                || self.module_shard_summaries.contains_key(mod_id)
            {
                return Ok(ch);
            }
        }

        // Hydrate existing shard memos before overwriting signature so unchanged functions retain
        // their cached FnBodyAst / TypecheckFnBody memos for function-level early cutoff.
        self.ensure_module_shard_loaded(mod_id);

        let ((sig, fn_names, has_statics), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));
            let prog = self.parsed_asts.get_cloned(mod_id);
            if let Some(p) = prog {
                let src = if program_has_template_bodies(&p) {
                    let path = PathBuf::from(self.module_path(mod_id));
                    self.read_source(&path).ok()
                } else {
                    None
                };
                Ok(extract_module_signature(&p, src.as_deref()))
            } else {
                Ok((CachedModuleSignature::default(), Vec::new(), false))
            }
        })?;

        let sig_fp = fingerprint_module_signature(&sig);
        let non_clif = !sig.extern_fns.is_empty()
            || !sig.statics.is_empty()
            || sig.fn_sigs.iter().any(|f| f.is_async);
        self.module_needs_lowering.insert(mod_id, sig.needs_lowering);
        self.module_has_non_cranelift_sig.insert(mod_id, non_clif);
        self.module_signatures.insert(mod_id, sig);
        self.module_fn_names.insert(mod_id, fn_names);
        self.module_has_statics.insert(mod_id, has_statics);
        self.loaded_sigs.insert(mod_id, true);
        self.loaded_caps.insert(mod_id, true);
        self.loaded_shards.insert(mod_id, true);
        self.dirty_shards.insert(mod_id, true);
        self.accumulated_delta_modules.insert(mod_id, true);
        self.index_dirty.store(true, Ordering::Relaxed);

        let (changed_at, _early_cutoff) =
            self.runtime
                .record_execution(key, sig_fp, deps, Vec::new(), 0);
        Ok(changed_at)
    }

    /// Executes or verifies `NameResolution(entry_id)` over all reachable modules in `topo_order`.
    fn query_name_resolution(
        &self,
        entry_id: ModuleId,
        topo_order: &[ModuleId],
    ) -> Result<(Revision, Option<Arc<ResolvedSymbols>>), QueryCycleError> {
        let key = QueryKey::NameResolution(entry_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };

        // Ensure module topology hasn't added/removed modules before accepting green
        let expected_deps: Vec<QueryKey> = topo_order
            .iter()
            .map(|&m| QueryKey::ModuleSignature(m))
            .collect();
        let deps_match = self
            .runtime
            .get_memo(&key)
            .map(|m| m.dependencies == expected_deps)
            .unwrap_or(false);

        if deps_match {
            if let Some(ch) = self.runtime.try_mark_green(&key, &verify_dep)? {
                return Ok((ch, None));
            }
        }

        let ((resolved, diags), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            for &m in topo_order {
                QueryRuntime::record_dependency(QueryKey::ModuleSignature(m));
            }
            let (paths, sigs) = self.snapshot_paths_and_sigs(topo_order);
            self.resolve_symbols_calls.fetch_add(1, Ordering::Relaxed);
            Ok(resolve_symbols_from_signatures(topo_order, &paths, &sigs))
        })?;

        let fp = fingerprint_resolved_symbols(&resolved, &diags);
        let (changed_at, _early_cutoff) =
            self.runtime.record_execution(key, fp, deps, diags, 0);
        Ok((changed_at, Some(Arc::new(resolved))))
    }

    /// Fast green check for `ModuleNameResolution(mod_id)`. Returns `Ok(true)` if green.
    fn try_mark_module_name_resolution_green(&self, mod_id: ModuleId) -> Result<bool, QueryCycleError> {
        let key = QueryKey::ModuleNameResolution(mod_id);
        let scoped_topo = self.transitive_imports_topo(mod_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };

        let mut expected_deps: Vec<QueryKey> = Vec::with_capacity(scoped_topo.len() * 2);
        for &m in &scoped_topo {
            expected_deps.push(QueryKey::ModuleImports(m));
            expected_deps.push(QueryKey::ModuleSignature(m));
        }

        let deps_match = self
            .runtime
            .get_memo(&key)
            .map(|m| m.dependencies == expected_deps)
            .unwrap_or(false);

        Ok(deps_match && self.runtime.try_mark_green(&key, &verify_dep)?.is_some())
    }

    /// Executes or verifies `ModuleNameResolution(mod_id)` scoped only to `mod_id` and its
    /// transitive imports, depending only on `ModuleImports(m)` and `ModuleSignature(m)` for
    /// modules in that transitive closure.
    fn query_module_name_resolution(&self, mod_id: ModuleId) -> Result<Revision, QueryCycleError> {
        let key = QueryKey::ModuleNameResolution(mod_id);
        let scoped_topo = self.transitive_imports_topo(mod_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };

        let mut expected_deps: Vec<QueryKey> = Vec::with_capacity(scoped_topo.len() * 2);
        for &m in &scoped_topo {
            expected_deps.push(QueryKey::ModuleImports(m));
            expected_deps.push(QueryKey::ModuleSignature(m));
        }

        let deps_match = self
            .runtime
            .get_memo(&key)
            .map(|m| m.dependencies == expected_deps)
            .unwrap_or(false);

        if deps_match {
            if let Some(ch) = self.runtime.try_mark_green(&key, &verify_dep)? {
                return Ok(ch);
            }
        }

        let ((resolved, diags), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            for &m in &scoped_topo {
                QueryRuntime::record_dependency(QueryKey::ModuleImports(m));
                QueryRuntime::record_dependency(QueryKey::ModuleSignature(m));
            }
            let (paths, sigs) = self.snapshot_paths_and_sigs(&scoped_topo);
            self.resolve_symbols_calls.fetch_add(1, Ordering::Relaxed);
            Ok(resolve_symbols_from_signatures(&scoped_topo, &paths, &sigs))
        })?;

        let fp = fingerprint_resolved_symbols(&resolved, &diags);
        // Diagnostics are already collected from whole-program `NameResolution(entry_id)`;
        // hashing `&diags` into `fp` still invalidates downstream queries when scoped errors change.
        let (changed_at, _early_cutoff) =
            self.runtime.record_execution(key, fp, deps, Vec::new(), 0);
        Ok(changed_at)
    }

    /// Ensures the parsed AST for `mod_id` is available in memory (lazily parsing if needed).
    fn ensure_parsed_ast(
        &self,
        mod_id: ModuleId,
        lex_us: Option<&AtomicU64>,
        parse_us: Option<&AtomicU64>,
    ) -> Option<Arc<Program>> {
        if let Some(ast) = self.parsed_asts.get_cloned(mod_id) {
            return Some(ast);
        }
        self.ensure_parsed_ast_calls.fetch_add(1, Ordering::Relaxed);
        let file_str = self.module_path(mod_id);
        let src = self.read_source(Path::new(&file_str)).ok()?;
        let t_lex = Instant::now();
        let (toks, _) = ichor_lexer::lex_lossy(&src);
        if let Some(acc) = lex_us {
            acc.fetch_add(t_lex.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        let t_parse = Instant::now();
        let (prog, _) = ichor_parser::parse_lossy_with_module_id(&toks, mod_id);
        if let Some(acc) = parse_us {
            acc.fetch_add(t_parse.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        let arc = Arc::new(prog);
        self.parsed_asts.insert(mod_id, Arc::clone(&arc));
        Some(arc)
    }

    /// Executes or verifies `FnBodyAst(mod_id, fn_name)` with semantic body fingerprinting.
    fn query_fn_body_ast(
        &self,
        mod_id: ModuleId,
        fn_name: &str,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
    ) -> Result<(Revision, usize), QueryCycleError> {
        let key = QueryKey::FnBodyAst(mod_id, fn_name.to_string());
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };

        if let Some(ch) = self.runtime.try_mark_green(&key, &verify_dep)? {
            let span_start = self
                .runtime
                .get_memo(&key)
                .map(|m| m.extra_span_start)
                .unwrap_or(0);
            return Ok((ch, span_start));
        }

        let ((fp, span_start), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));
            let ast = self.ensure_parsed_ast(mod_id, Some(lex_us), Some(parse_us));
            if let Some(prog) = ast {
                if let Some((_, method)) = find_impl_method_by_key(&prog, fn_name) {
                    return Ok((fingerprint_fn_body(method), method.span.start));
                }
                for item in &prog.items {
                    if let Item::Function(f) = item {
                        if f.name == fn_name {
                            return Ok((fingerprint_fn_body(f), f.span.start));
                        }
                    }
                }
            }
            Ok((Fingerprint::ZERO, 0))
        })?;

        let (changed_at, _) =
            self.runtime
                .record_execution(key, fp, deps, Vec::new(), span_start);
        self.dirty_shards.insert(mod_id, true);
        Ok((changed_at, span_start))
    }

    /// Probes `FnBodyAst` and `TypecheckFnBody` for a single function.
    /// Returns `Ok(None)` if green, or `Ok(Some(fn_span_start))` if RED and needs typechecking.
    fn probe_typecheck_fn_body(
        &self,
        entry_id: ModuleId,
        mod_id: ModuleId,
        fn_name: &str,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
    ) -> Result<Option<usize>, QueryCycleError> {
        let (_, fn_span_start) = self.query_fn_body_ast(mod_id, fn_name, lex_us, parse_us)?;
        let key = QueryKey::TypecheckFnBody(mod_id, fn_name.to_string());

        // If the previous memo had non-empty diagnostics and the function's byte offset shifted,
        // force re-execution so diagnostic spans remain byte-exact.
        // Also require the memo to depend on whole-program `NameResolution(entry_id)`.
        let (span_invalidated, deps_match) = self
            .runtime
            .get_memo(&key)
            .map(|m| {
                (
                    !m.diagnostics.is_empty() && m.extra_span_start != fn_span_start,
                    m.dependencies.contains(&QueryKey::NameResolution(entry_id)),
                )
            })
            .unwrap_or((false, false));

        if !span_invalidated && deps_match {
            let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
                Ok(self
                    .runtime
                    .get_memo(dep)
                    .map(|m| m.changed_at)
                    .unwrap_or(self.runtime.current_revision()))
            };
            if self.runtime.try_mark_green(&key, &verify_dep)?.is_some() {
                return Ok(None);
            }
        }
        Ok(Some(fn_span_start))
    }

    /// Executes RED `TypecheckFnBody(mod_id, fn_name)` (typeck + borrowck).
    #[allow(clippy::too_many_arguments)]
    fn execute_typecheck_fn_body(
        &self,
        entry_id: ModuleId,
        mod_id: ModuleId,
        fn_name: &str,
        fn_span_start: usize,
        topo_order: &[ModuleId],
        shared_symbols: &RwLock<Option<Arc<ResolvedSymbols>>>,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
        typeck_us: &AtomicU64,
        borrowck_us: &AtomicU64,
    ) -> Result<(), QueryCycleError> {
        let key = QueryKey::TypecheckFnBody(mod_id, fn_name.to_string());

        // RED: lazily ensure resolved TypedProgram + TypeEnv skeleton is built in memory
        let existing_symbols = shared_symbols.read().unwrap().clone();
        let symbols_arc = if let Some(s) = existing_symbols {
            s
        } else {
            let mut guard = shared_symbols.write().unwrap();
            if let Some(s) = guard.clone() {
                s
            } else {
                let (paths, sigs) = self.snapshot_paths_and_sigs(topo_order);
                self.resolve_symbols_calls.fetch_add(1, Ordering::Relaxed);
                let (resolved, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
                let arc = Arc::new(resolved);
                *guard = Some(Arc::clone(&arc));
                arc
            }
        };

        let file_str = self.module_path(mod_id);
        let (diags, deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::NameResolution(entry_id));
            QueryRuntime::record_dependency(QueryKey::FnBodyAst(mod_id, fn_name.to_string()));

            let Some(prog) = self.ensure_parsed_ast(mod_id, Some(lex_us), Some(parse_us)) else {
                return Ok(Vec::new());
            };
            let (fn_def, expr_types, method_receiver_modes, tc_errs) =
                if let Some((imp, method)) = find_impl_method_by_key(&prog, fn_name) {
                    let t_tc = Instant::now();
                    let (et, rm, errs) = ichor_typeck::check_single_impl_method_with_env_and_receivers(
                        imp,
                        method,
                        &symbols_arc.typed.structs,
                        &symbols_arc.typed.functions,
                        &symbols_arc.typed.statics,
                        &symbols_arc.typed.trait_impls,
                        &symbols_arc.env,
                    );
                    typeck_us.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);
                    (method, et, rm, errs)
                } else {
                    let Some(fn_def) = prog.items.iter().find_map(|it| match it {
                        Item::Function(f) if f.name == fn_name => Some(f),
                        _ => None,
                    }) else {
                        return Ok(Vec::new());
                    };
                    let t_tc = Instant::now();
                    let (et, rm, errs) = ichor_typeck::check_single_fn_with_env_and_receivers(
                        fn_def,
                        &symbols_arc.typed.structs,
                        &symbols_arc.typed.functions,
                        &symbols_arc.typed.statics,
                        &symbols_arc.typed.trait_impls,
                        &symbols_arc.env,
                    );
                    typeck_us.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);
                    (fn_def, et, rm, errs)
                };

            let t_bc = Instant::now();
            let bc_errs = ichor_borrowck::check_single_fn_borrows_with_expr_types_and_receivers(
                fn_def,
                &symbols_arc.typed,
                &expr_types,
                &method_receiver_modes,
                Some(&symbols_arc.param_modes),
            );
            borrowck_us.fetch_add(t_bc.elapsed().as_micros() as u64, Ordering::Relaxed);

            self.fn_expr_types
                .insert((mod_id, fn_name.to_string()), expr_types);

            let mut all_diags = Vec::with_capacity(tc_errs.len() + bc_errs.len());
            for d in tc_errs {
                all_diags.push(d.with_file(file_str.clone()));
            }
            for d in bc_errs {
                all_diags.push(d.with_file(file_str.clone()));
            }
            Ok(all_diags)
        })?;

        let fp = fingerprint_diagnostics(&diags);
        self.runtime
            .record_execution(key, fp, deps, diags, fn_span_start);
        self.dirty_shards.insert(mod_id, true);
        Ok(())
    }

    /// Executes or verifies `TypecheckModuleStatics(mod_id)` (statics and consts).
    #[allow(clippy::too_many_arguments)]
    fn query_typecheck_statics(
        &self,
        entry_id: ModuleId,
        mod_id: ModuleId,
        topo_order: &[ModuleId],
        shared_symbols: &RwLock<Option<Arc<ResolvedSymbols>>>,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
        typeck_us: &AtomicU64,
    ) -> Result<(), QueryCycleError> {
        let key = QueryKey::TypecheckModuleStatics(mod_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };
        let deps_match = self
            .runtime
            .get_memo(&key)
            .map(|m| m.dependencies.contains(&QueryKey::NameResolution(entry_id)))
            .unwrap_or(false);
        if deps_match && self.runtime.try_mark_green(&key, &verify_dep)?.is_some() {
            return Ok(());
        }

        let existing_symbols = shared_symbols.read().unwrap().clone();
        let symbols_arc = if let Some(s) = existing_symbols {
            s
        } else {
            let mut guard = shared_symbols.write().unwrap();
            if let Some(s) = guard.clone() {
                s
            } else {
                let (paths, sigs) = self.snapshot_paths_and_sigs(topo_order);
                self.resolve_symbols_calls.fetch_add(1, Ordering::Relaxed);
                let (resolved, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
                let arc = Arc::new(resolved);
                *guard = Some(Arc::clone(&arc));
                arc
            }
        };

        let file_str = self.module_path(mod_id);
        let ((fp, diags), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::NameResolution(entry_id));
            QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));

            let Some(prog) = self.ensure_parsed_ast(mod_id, Some(lex_us), Some(parse_us)) else {
                return Ok((Fingerprint::ZERO, Vec::new()));
            };
            let parsed_modules: Vec<Arc<Program>> = topo_order
                .iter()
                .filter_map(|&mid| self.ensure_parsed_ast(mid, Some(lex_us), Some(parse_us)))
                .collect();
            let mut const_inits: HashMap<String, &Expr> = HashMap::new();
            for mp in &parsed_modules {
                collect_const_inits_from_items(&mp.items, &mut const_inits);
            }
            collect_const_inits_from_items(&prog.items, &mut const_inits);

            let mut h = Hasher128::new();
            let mut diags = Vec::new();
            let t_tc = Instant::now();
            for item in &prog.items {
                match item {
                    Item::Static(st) => {
                        h.write_fingerprint(fingerprint_static_init(st));
                        let (_et, _val, errs) = ichor_typeck::check_single_static_with_env_and_consts(
                            st,
                            &symbols_arc.typed.structs,
                            &symbols_arc.typed.functions,
                            &symbols_arc.typed.statics,
                            &symbols_arc.typed.trait_impls,
                            &symbols_arc.env,
                            &const_inits,
                        );
                        for d in errs {
                            diags.push(d.with_file(file_str.clone()));
                        }
                    }
                    Item::Const(c) => {
                        h.write_fingerprint(fingerprint_const_init(c));
                        let (_et, _val, errs) = ichor_typeck::check_single_const_with_env_and_consts(
                            c,
                            &symbols_arc.typed.structs,
                            &symbols_arc.typed.functions,
                            &symbols_arc.typed.statics,
                            &symbols_arc.typed.trait_impls,
                            &symbols_arc.env,
                            &const_inits,
                        );
                        for d in errs {
                            diags.push(d.with_file(file_str.clone()));
                        }
                    }
                    _ => {}
                }
            }
            typeck_us.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);
            h.write_fingerprint(fingerprint_diagnostics(&diags));
            Ok((h.finish(), diags))
        })?;

        self.runtime.record_execution(key, fp, deps, diags, 0);
        self.dirty_shards.insert(mod_id, true);
        Ok(())
    }

    /// Executes or verifies `TypecheckLoweredModule(mod_id)` (per-module normative lowering +
    /// typecheck + borrowck without re-parsing green modules).
    #[allow(clippy::too_many_arguments)]
    fn query_typecheck_lowered_module(
        &self,
        entry_id: ModuleId,
        mod_id: ModuleId,
        topo_order: &[ModuleId],
        shared_symbols: &RwLock<Option<Arc<ResolvedSymbols>>>,
        lex_us: &AtomicU64,
        parse_us: &AtomicU64,
        typeck_us: &AtomicU64,
        borrowck_us: &AtomicU64,
    ) -> Result<(), QueryCycleError> {
        let key = QueryKey::TypecheckLoweredModule(mod_id);
        let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
            Ok(self
                .runtime
                .get_memo(dep)
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision()))
        };
        let deps_match = self
            .runtime
            .get_memo(&key)
            .map(|m| m.dependencies.contains(&QueryKey::NameResolution(entry_id)))
            .unwrap_or(false);
        if deps_match && self.runtime.try_mark_green(&key, &verify_dep)?.is_some() {
            return Ok(());
        }

        let existing_symbols = shared_symbols.read().unwrap().clone();
        let symbols_arc = if let Some(s) = existing_symbols {
            s
        } else {
            let mut guard = shared_symbols.write().unwrap();
            if let Some(s) = guard.clone() {
                s
            } else {
                let (paths, sigs) = self.snapshot_paths_and_sigs(topo_order);
                self.resolve_symbols_calls.fetch_add(1, Ordering::Relaxed);
                let (resolved, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
                let arc = Arc::new(resolved);
                *guard = Some(Arc::clone(&arc));
                arc
            }
        };

        let file_str = self.module_path(mod_id);
        let (diags, deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));
            QueryRuntime::record_dependency(QueryKey::NameResolution(entry_id));

            let (codegen_opt, diags) = self.lower_and_check_module(
                mod_id,
                topo_order,
                &symbols_arc,
                &file_str,
                Some(lex_us),
                Some(parse_us),
                Some(typeck_us),
                Some(borrowck_us),
            );
            if let Some(cg) = codegen_opt {
                let spec_names: Vec<String> = cg
                    .specializations
                    .iter()
                    .filter_map(|item| match item {
                        Item::Function(f) => Some(f.name.clone()),
                        _ => None,
                    })
                    .collect();
                self.module_spec_deps.insert(mod_id, spec_names);
                self.accumulated_delta_modules.insert(mod_id, true);
                self.index_dirty.store(true, Ordering::Relaxed);
                self.lowered_modules.insert(mod_id, cg);
            }
            Ok(diags)
        })?;

        let fp = fingerprint_diagnostics(&diags);
        self.runtime.record_execution(key, fp, deps, diags, 0);
        self.dirty_shards.insert(mod_id, true);
        Ok(())
    }

    /// Runs the full query-based red-green parallel frontend check starting from `entry_path`.
    pub fn check_project(
        &self,
        entry_path: &Path,
        resolver: &ImportResolver<'_>,
        opts: &FrontendCheckOptions,
    ) -> FrontendCheckOutput {
        let total_start = Instant::now();
        let build_start_time = SystemTime::now();
        let lex_us = AtomicU64::new(0);
        let parse_us = AtomicU64::new(0);
        let typeck_us = AtomicU64::new(0);
        let borrowck_us = AtomicU64::new(0);

        let (entry_id, _) = self.intern_module(entry_path);

        // Phase 1: Adaptive BFS module discovery + FileSource / Lex / Parse / ModuleImports.
        // Fast sequential probe checks (mtime, size) + green ModuleImports; spawns worker threads
        // only when more than 1 module in the frontier is RED and actually requires lex/parse.
        let mut discovered: HashSet<ModuleId> = HashSet::new();
        discovered.insert(entry_id);
        let mut frontier: Vec<ModuleId> = vec![entry_id];

        while !frontier.is_empty() {
            let mut next_imports: Vec<(ModuleId, Vec<ModuleId>)> =
                Vec::with_capacity(frontier.len());
            let mut red_frontier: Vec<(ModuleId, Option<String>, Fingerprint)> = Vec::new();

            for &mid in &frontier {
                match self.probe_module_source_and_try_green(mid, build_start_time) {
                    Ok(Ok(imps)) => next_imports.push((mid, imps)),
                    Ok(Err((source_opt, src_fp))) => red_frontier.push((mid, source_opt, src_fp)),
                    Err(_) => next_imports.push((mid, Vec::new())),
                }
            }

            if opts.parallel && red_frontier.len() > 1 {
                let num_threads = std::thread::available_parallelism()
                    .map(|n| n.get())
                    .unwrap_or(1)
                    .min(red_frontier.len());
                let chunk_size = red_frontier.len().div_ceil(num_threads);
                let red_results: Vec<(ModuleId, Vec<ModuleId>)> = std::thread::scope(|scope| {
                    let mut handles = Vec::new();
                    let mut iter = red_frontier.into_iter();
                    loop {
                        let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
                        if chunk.is_empty() {
                            break;
                        }
                        let lex_ref = &lex_us;
                        let parse_ref = &parse_us;
                        handles.push(scope.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            for (mid, source_opt, src_fp) in chunk {
                                let imps = self
                                    .execute_module_parse_and_imports(
                                        mid, source_opt, src_fp, resolver, lex_ref, parse_ref,
                                    )
                                    .unwrap_or_default();
                                out.push((mid, imps));
                            }
                            out
                        }));
                    }
                    handles
                        .into_iter()
                        .flat_map(|h| h.join().unwrap())
                        .collect()
                });
                next_imports.extend(red_results);
            } else {
                for (mid, source_opt, src_fp) in red_frontier {
                    let imps = self
                        .execute_module_parse_and_imports(
                            mid, source_opt, src_fp, resolver, &lex_us, &parse_us,
                        )
                        .unwrap_or_default();
                    next_imports.push((mid, imps));
                }
            }

            let mut next_frontier = Vec::new();
            for (_mid, imps) in next_imports {
                for dep in imps {
                    if discovered.insert(dep) {
                        next_frontier.push(dep);
                    }
                }
            }
            frontier = next_frontier;
        }

        // Phase 1b: Deterministic DFS for topological ordering & circular module import detection
        let mut topo_order: Vec<ModuleId> = Vec::new();
        let mut cycle_diags: Vec<Diagnostic> = Vec::new();
        {
            let mut visited: HashSet<ModuleId> = HashSet::new();
            let mut active: Vec<ModuleId> = Vec::new();

            fn dfs_topo(
                mid: ModuleId,
                imports_map: &ShardedModuleMap<Vec<ModuleId>>,
                paths_map: &ShardedModuleMap<String>,
                visited: &mut HashSet<ModuleId>,
                active: &mut Vec<ModuleId>,
                topo_order: &mut Vec<ModuleId>,
                cycle_diags: &mut Vec<Diagnostic>,
            ) {
                if visited.contains(&mid) {
                    return;
                }
                if let Some(pos) = active.iter().position(|&id| id == mid) {
                    let mut chain: Vec<String> = active[pos..]
                        .iter()
                        .map(|&id| paths_map.get_cloned(id).unwrap_or_default())
                        .collect();
                    let cur_path = paths_map.get_cloned(mid).unwrap_or_default();
                    chain.push(cur_path.clone());
                    cycle_diags.push(
                        Diagnostic::error(
                            "E0122",
                            format!(
                                "circular module import involving `{}` ({})",
                                cur_path,
                                chain.join(" -> ")
                            ),
                            Span::dummy(),
                        )
                        .with_file(cur_path),
                    );
                    return;
                }
                active.push(mid);
                if let Some(deps) = imports_map.get_cloned(mid) {
                    for dep in deps {
                        dfs_topo(
                            dep,
                            imports_map,
                            paths_map,
                            visited,
                            active,
                            topo_order,
                            cycle_diags,
                        );
                    }
                }
                active.pop();
                visited.insert(mid);
                topo_order.push(mid);
            }

            dfs_topo(
                entry_id,
                &self.module_imports,
                &self.id_to_path,
                &mut visited,
                &mut active,
                &mut topo_order,
                &mut cycle_diags,
            );
        }

        // Phase 2: Adaptive ModuleSignature extraction (early cutoff on body-only edits).
        let mut dirty_sig_mods: Vec<ModuleId> = Vec::new();
        for &mid in &topo_order {
            if !self.try_mark_module_signature_green(mid).unwrap_or(false) {
                dirty_sig_mods.push(mid);
            }
        }
        if opts.parallel && dirty_sig_mods.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(dirty_sig_mods.len());
            let chunk_size = dirty_sig_mods.len().div_ceil(num_threads);
            std::thread::scope(|scope| {
                let handles: Vec<_> = dirty_sig_mods
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            for &mid in chunk {
                                let _ = self.query_module_signature(mid);
                            }
                        })
                    })
                    .collect();
                for h in handles {
                    h.join().unwrap();
                }
            });
        } else {
            for &mid in &dirty_sig_mods {
                let _ = self.query_module_signature(mid);
            }
        }

        // Phase 3: Whole-program NameResolution (for E0200/E0201/E0243 and flat-namespace
        // TypecheckFnBody / TypecheckModuleStatics / TypecheckLoweredModule deps) + per-module
        // ModuleNameResolution.
        let (nr_changed_at, initial_symbols) = self
            .query_name_resolution(entry_id, &topo_order)
            .unwrap_or((self.runtime.current_revision(), None));
        let initial_symbols_present = initial_symbols.is_some();
        let shared_symbols = RwLock::new(initial_symbols);

        let mut dirty_nr_mods: Vec<ModuleId> = Vec::new();
        for &mid in &topo_order {
            if !self
                .try_mark_module_name_resolution_green(mid)
                .unwrap_or(false)
            {
                dirty_nr_mods.push(mid);
            }
        }
        if opts.parallel && dirty_nr_mods.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(dirty_nr_mods.len());
            let chunk_size = dirty_nr_mods.len().div_ceil(num_threads);
            std::thread::scope(|scope| {
                let handles: Vec<_> = dirty_nr_mods
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            for &mid in chunk {
                                let _ = self.query_module_name_resolution(mid);
                            }
                        })
                    })
                    .collect();
                for h in handles {
                    h.join().unwrap();
                }
            });
        } else {
            for &mid in &dirty_nr_mods {
                let _ = self.query_module_name_resolution(mid);
            }
        }

        // Phase 4: Adaptive per-function TypecheckFnBody (+ borrowck), static/const checks,
        // and per-module TypecheckLoweredModule for modules requiring normative lowering.
        // Green modules whose shard summary proves all functions/statics/lowered checks are
        // up-to-date with zero diagnostics are skipped without loading their shard from disk.
        let mut active_candidates: Vec<ModuleId> = Vec::new();
        for &mid in &topo_order {
            let parse_changed = self
                .runtime
                .get_memo(&QueryKey::ParseModule(mid))
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision());
            let mod_nr_changed = self
                .runtime
                .get_memo(&QueryKey::ModuleNameResolution(mid))
                .map(|m| m.changed_at)
                .unwrap_or(self.runtime.current_revision());
            let module_shortcut_green = !self.dirty_shards.contains_key(mid)
                && self
                    .module_shard_summaries
                    .get_cloned(mid)
                    .map(|s| {
                        s.verified_at > Revision::ZERO
                            && !s.has_diagnostics
                            && parse_changed <= s.verified_at
                            && mod_nr_changed <= s.verified_at
                            && nr_changed_at <= s.verified_at
                    })
                    .unwrap_or(false);

            if module_shortcut_green {
                if let Some(s) = self.module_shard_summaries.get_cloned(mid) {
                    self.runtime.add_green_hits(s.query_count as usize);
                }
                continue;
            }
            active_candidates.push(mid);
        }

        let mut generic_fn_names: HashSet<String> = HashSet::new();
        let mut traits_with_defaults: HashSet<String> = HashSet::new();
        let any_normative = self.any_module_uses_normative(&topo_order)
            || self.any_module_needs_lowering(&topo_order);
        if any_normative && !active_candidates.is_empty() {
            for &mid in &topo_order {
                if !(self.module_uses_normative(mid) || self.module_needs_lowering(mid)) {
                    continue;
                }
                self.ensure_module_signature_loaded(mid);
                if let Some(sig) = self.module_signatures.get_cloned(mid) {
                    for f in &sig.fn_sigs {
                        if !f.generics.is_empty() {
                            generic_fn_names.insert(f.name.clone());
                        }
                    }
                    for t in &sig.traits {
                        if t.methods.iter().any(|m| m.has_default_body) {
                            traits_with_defaults.insert(t.name.clone());
                        }
                    }
                }
            }
        }

        let mut active_phase4_mods: Vec<ModuleId> = Vec::new();
        let mut fn_work_all: Vec<(ModuleId, String)> = Vec::new();
        let mut dirty_fn_work: Vec<(ModuleId, String, usize)> = Vec::new();
        let mut static_work: Vec<ModuleId> = Vec::new();
        let mut lowered_work: Vec<ModuleId> = Vec::new();
        for &mid in &active_candidates {
            self.ensure_module_shard_loaded(mid);
            if any_normative && !generic_fn_names.is_empty() {
                self.ensure_module_cap_summary_loaded(mid);
            }
            active_phase4_mods.push(mid);

            let mod_needs_lowering = if any_normative {
                self.module_signatures
                    .with_val(mid, |s| {
                        if s.needs_lowering {
                            return true;
                        }
                        if !traits_with_defaults.is_empty()
                            && s.impls.iter().any(|imp| {
                                imp.trait_ref.as_ref().is_some_and(|tr| {
                                    traits_with_defaults.contains(&base_type_name_for_lowering(tr))
                                })
                            })
                        {
                            return true;
                        }
                        if !generic_fn_names.is_empty()
                            && s.cap_summary
                                .call_sites
                                .iter()
                                .any(|(callee, _)| generic_fn_names.contains(callee))
                        {
                            return true;
                        }
                        false
                    })
                    .unwrap_or(false)
            } else {
                false
            };

            if mod_needs_lowering {
                lowered_work.push(mid);
            } else {
                if let Some(names) = self.module_fn_names.get_cloned(mid) {
                    for name in names {
                        if let Ok(Some(span_start)) =
                            self.probe_typecheck_fn_body(entry_id, mid, &name, &lex_us, &parse_us)
                        {
                            dirty_fn_work.push((mid, name.clone(), span_start));
                        }
                        fn_work_all.push((mid, name));
                    }
                }
                if self.module_has_statics.get_cloned(mid).unwrap_or(false) {
                    static_work.push(mid);
                }
            }
        }

        if opts.parallel && lowered_work.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(lowered_work.len());
            let chunk_size = lowered_work.len().div_ceil(num_threads);
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for chunk in lowered_work.chunks(chunk_size) {
                    let topo_ref = &topo_order;
                    let sym_ref = &shared_symbols;
                    let lex_ref = &lex_us;
                    let parse_ref = &parse_us;
                    let tc_ref = &typeck_us;
                    let bc_ref = &borrowck_us;
                    handles.push(scope.spawn(move || {
                        for &mid in chunk {
                            let _ = self.query_typecheck_lowered_module(
                                entry_id, mid, topo_ref, sym_ref, lex_ref, parse_ref, tc_ref,
                                bc_ref,
                            );
                        }
                    }));
                }
                for h in handles {
                    h.join().unwrap();
                }
            });
        } else {
            for &mid in &lowered_work {
                let _ = self.query_typecheck_lowered_module(
                    entry_id,
                    mid,
                    &topo_order,
                    &shared_symbols,
                    &lex_us,
                    &parse_us,
                    &typeck_us,
                    &borrowck_us,
                );
            }
        }

        // Under Ichor's flat global namespace, any dirty module may reference symbols from
        // sibling modules in `topo_order`, so lazy `ResolvedSymbols` construction covers
        // the full `topo_order` whenever Phase 4 has dirty work.
        let phase4_symbol_topo: Vec<ModuleId> =
            if initial_symbols_present
                || !lowered_work.is_empty()
                || !dirty_fn_work.is_empty()
                || !static_work.is_empty()
            {
                topo_order.clone()
            } else {
                Vec::new()
            };

        if opts.parallel && dirty_fn_work.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(dirty_fn_work.len());
            let chunk_size = dirty_fn_work.len().div_ceil(num_threads);
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for chunk in dirty_fn_work.chunks(chunk_size) {
                    let topo_ref = &phase4_symbol_topo;
                    let sym_ref = &shared_symbols;
                    let lex_ref = &lex_us;
                    let parse_ref = &parse_us;
                    let tc_ref = &typeck_us;
                    let bc_ref = &borrowck_us;
                    handles.push(scope.spawn(move || {
                        for (mid, fname, span_start) in chunk {
                            let _ = self.execute_typecheck_fn_body(
                                entry_id,
                                *mid,
                                fname,
                                *span_start,
                                topo_ref,
                                sym_ref,
                                lex_ref,
                                parse_ref,
                                tc_ref,
                                bc_ref,
                            );
                        }
                    }));
                }
                for h in handles {
                    h.join().unwrap();
                }
            });
        } else {
            for (mid, fname, span_start) in &dirty_fn_work {
                let _ = self.execute_typecheck_fn_body(
                    entry_id,
                    *mid,
                    fname,
                    *span_start,
                    &phase4_symbol_topo,
                    &shared_symbols,
                    &lex_us,
                    &parse_us,
                    &typeck_us,
                    &borrowck_us,
                );
            }
        }

        for mid in &static_work {
            let _ = self.query_typecheck_statics(
                entry_id,
                *mid,
                &phase4_symbol_topo,
                &shared_symbols,
                &lex_us,
                &parse_us,
                &typeck_us,
            );
        }

        // Update shard summaries for all modules that participated in Phase 4.
        let cur_rev = self.runtime.current_revision();
        for &mid in &active_phase4_mods {
            let shard_memos = self.runtime.snapshot_module_shard_memos(mid);
            let mut min_verified = cur_rev;
            let mut has_diagnostics = false;
            for m in shard_memos.values() {
                if m.verified_at < min_verified {
                    min_verified = m.verified_at;
                }
                if !m.diagnostics.is_empty() {
                    has_diagnostics = true;
                }
            }
            let mut cap_intrinsic_flags = if self.loaded_caps.contains_key(mid) {
                self.module_signatures
                    .with_val(mid, |s| s.cap_summary.intrinsic_flags())
                    .unwrap_or(0)
            } else {
                self.module_shard_summaries
                    .with_val(mid, |s| s.cap_intrinsic_flags & !CAP_FLAG_HAS_EXTERNAL_MOD)
                    .unwrap_or(0)
            };
            let has_ext_mod = self.module_has_external_mod.get_cloned(mid).unwrap_or_else(|| {
                self.module_shard_summaries
                    .with_val(mid, |s| (s.cap_intrinsic_flags & CAP_FLAG_HAS_EXTERNAL_MOD) != 0)
                    .unwrap_or(false)
            });
            if has_ext_mod {
                cap_intrinsic_flags |= CAP_FLAG_HAS_EXTERNAL_MOD;
            }
            let summary = ModuleShardSummary {
                verified_at: min_verified,
                has_diagnostics,
                query_count: shard_memos.len() as u32,
                cap_intrinsic_flags,
            };
            if self.module_shard_summaries.get_cloned(mid) != Some(summary) {
                self.module_shard_summaries.insert(mid, summary);
                self.accumulated_delta_modules.insert(mid, true);
                self.index_dirty.store(true, Ordering::Relaxed);
            }
        }

        // Phase 5: Deterministic diagnostic collection & sorting
        let mut collector = DiagnosticCollector::with_max_errors_per_file(opts.max_errors_per_file);
        for &mid in &topo_order {
            for key in [
                QueryKey::FileSource(mid),
                QueryKey::LexModule(mid),
                QueryKey::ParseModule(mid),
                QueryKey::ModuleImports(mid),
                QueryKey::ModuleSignature(mid),
            ] {
                if let Some(memo) = self.runtime.get_memo(&key) {
                    collector.extend(memo.diagnostics);
                }
            }
        }
        collector.extend(cycle_diags);
        if let Some(memo) = self.runtime.get_memo(&QueryKey::NameResolution(entry_id)) {
            collector.extend(memo.diagnostics);
        }
        for &mid in &lowered_work {
            if let Some(memo) = self
                .runtime
                .get_memo(&QueryKey::TypecheckLoweredModule(mid))
            {
                collector.extend(memo.diagnostics);
            }
        }
        for (mid, fname) in &fn_work_all {
            if let Some(memo) = self
                .runtime
                .get_memo(&QueryKey::TypecheckFnBody(*mid, fname.clone()))
            {
                collector.extend(memo.diagnostics);
            }
        }
        for &mid in &static_work {
            if let Some(memo) = self
                .runtime
                .get_memo(&QueryKey::TypecheckModuleStatics(mid))
            {
                collector.extend(memo.diagnostics);
            }
        }

        let diagnostics = collector.finalize();
        let stats = self.runtime.snapshot_stats();

        let mut module_files = Vec::with_capacity(topo_order.len());
        let mut module_ids = HashMap::with_capacity(topo_order.len());
        for &mid in &topo_order {
            if let Some(p) = self.id_to_path.get_cloned(mid) {
                let pb = PathBuf::from(p);
                module_files.push(pb.clone());
                module_ids.insert(pb, mid);
            }
        }

        let timings = FrontendTimings {
            lex_us: lex_us.load(Ordering::Relaxed) as u128,
            parse_us: parse_us.load(Ordering::Relaxed) as u128,
            typeck_us: typeck_us.load(Ordering::Relaxed) as u128,
            borrowck_us: borrowck_us.load(Ordering::Relaxed) as u128,
            total_us: total_start.elapsed().as_micros(),
        };

        let resolved_symbols = shared_symbols.into_inner().unwrap();
        let resolved_symbols_modules = if resolved_symbols.is_some() {
            phase4_symbol_topo
        } else {
            Vec::new()
        };

        FrontendCheckOutput {
            diagnostics,
            timings,
            stats,
            entry_id,
            topo_order,
            module_files,
            module_ids,
            resolved_symbols,
            resolved_symbols_modules,
        }
    }

    /// Incrementally discovers the transitive module dependency graph starting from `entry_path`
    /// using the red-green `FileSource` / `LexModule` / `ParseModule` / `ModuleImports` queries
    /// (honoring in-memory source overlays) and returns modules in deterministic topological order.
    pub fn discover_module_graph(
        &self,
        entry_path: &Path,
        resolver: &ImportResolver<'_>,
    ) -> ModuleGraphDiscovery {
        let lex_us = AtomicU64::new(0);
        let parse_us = AtomicU64::new(0);

        let (entry_id, _) = self.intern_module(entry_path);

        let mut discovered: HashSet<ModuleId> = HashSet::new();
        discovered.insert(entry_id);
        let mut frontier: Vec<ModuleId> = vec![entry_id];

        while !frontier.is_empty() {
            let mut next_frontier = Vec::new();
            for mid in frontier {
                let imps = self
                    .process_module_parse_and_imports(mid, resolver, &lex_us, &parse_us)
                    .unwrap_or_default();
                for dep in imps {
                    if discovered.insert(dep) {
                        next_frontier.push(dep);
                    }
                }
            }
            frontier = next_frontier;
        }

        let mut topo_order: Vec<ModuleId> = Vec::new();
        let mut cycle_diagnostics: Vec<Diagnostic> = Vec::new();
        {
            let mut visited: HashSet<ModuleId> = HashSet::new();
            let mut active: Vec<ModuleId> = Vec::new();

            fn dfs_topo(
                mid: ModuleId,
                imports_map: &ShardedModuleMap<Vec<ModuleId>>,
                paths_map: &ShardedModuleMap<String>,
                visited: &mut HashSet<ModuleId>,
                active: &mut Vec<ModuleId>,
                topo_order: &mut Vec<ModuleId>,
                cycle_diags: &mut Vec<Diagnostic>,
            ) {
                if visited.contains(&mid) {
                    return;
                }
                if let Some(pos) = active.iter().position(|&id| id == mid) {
                    let mut chain: Vec<String> = active[pos..]
                        .iter()
                        .map(|&id| paths_map.get_cloned(id).unwrap_or_default())
                        .collect();
                    let cur_path = paths_map.get_cloned(mid).unwrap_or_default();
                    chain.push(cur_path.clone());
                    cycle_diags.push(
                        Diagnostic::error(
                            "E0122",
                            format!(
                                "circular module import involving `{}` ({})",
                                cur_path,
                                chain.join(" -> ")
                            ),
                            Span::dummy(),
                        )
                        .with_file(cur_path),
                    );
                    return;
                }
                active.push(mid);
                if let Some(deps) = imports_map.get_cloned(mid) {
                    for dep in deps {
                        dfs_topo(
                            dep,
                            imports_map,
                            paths_map,
                            visited,
                            active,
                            topo_order,
                            cycle_diags,
                        );
                    }
                }
                active.pop();
                visited.insert(mid);
                topo_order.push(mid);
            }

            dfs_topo(
                entry_id,
                &self.module_imports,
                &self.id_to_path,
                &mut visited,
                &mut active,
                &mut topo_order,
                &mut cycle_diagnostics,
            );
        }

        let entry_import_diagnostics = self
            .runtime
            .get_memo(&QueryKey::ModuleImports(entry_id))
            .map(|m| m.diagnostics)
            .unwrap_or_default();

        let module_files: Vec<PathBuf> = topo_order
            .iter()
            .filter_map(|&mid| self.id_to_path.get_cloned(mid).map(PathBuf::from))
            .collect();

        ModuleGraphDiscovery {
            entry_id,
            topo_order,
            module_files,
            entry_import_diagnostics,
            cycle_diagnostics,
        }
    }
}

/// Convenience one-shot incremental frontend check that loads the disk cache (if `opts.cache_dir`
/// is `Some`), runs the parallel red-green frontend pipeline, and persists the updated cache.
pub fn check_project_incremental(
    entry_path: &Path,
    resolver: &ImportResolver<'_>,
    opts: &FrontendCheckOptions,
) -> FrontendCheckOutput {
    let frontend = match &opts.cache_dir {
        Some(dir) => IncrementalFrontend::load_or_new(dir, &opts.compiler_version),
        None => IncrementalFrontend::new(&opts.compiler_version),
    };
    let output = frontend.check_project(entry_path, resolver, opts);
    if let Some(dir) = &opts.cache_dir {
        let _ = frontend.save_to_dir(dir);
    }
    output
}
