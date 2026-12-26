use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;

use ichor_ast::*;
use ichor_span::{Diagnostic, DiagnosticCollector, Span, DEFAULT_MAX_ERRORS_PER_FILE};
use ichor_typeck::{FnSig, StaticInfo, StructInfo, TraitImplInfo, Type, TypedProgram};

use crate::cache::{
    load_disk_cache, save_disk_cache, CacheLoadError, CachedFnSig, CachedModuleSignature,
    CachedStaticSig, DiskCacheData, CACHE_FILENAME,
};
use crate::engine::{ModuleId, QueryCycleError, QueryKey, QueryRuntime, QueryStats, Revision};
use crate::fingerprint::{
    fingerprint_bytes, fingerprint_diagnostics, fingerprint_fn_body, fingerprint_static_init,
    hash_extern_fn_semantic, hash_fn_sig_semantic, hash_static_sig_semantic,
    hash_struct_def_semantic, hash_trait_impl_semantic, Fingerprint, Hasher128,
};

/// Canonical `.ichor` source file extension.
pub const SOURCE_EXTENSION: &str = "ichor";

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

fn extract_module_signature(prog: &Program) -> (CachedModuleSignature, Vec<String>, bool) {
    let mut sig = CachedModuleSignature::default();
    let mut fn_names = Vec::new();
    let mut has_statics = false;

    for item in &prog.items {
        match item {
            Item::Struct(s) => sig.structs.push(s.clone()),
            Item::Function(f) => {
                fn_names.push(f.name.clone());
                sig.fn_sigs.push(CachedFnSig {
                    attrs: f.attrs.clone(),
                    is_unsafe: f.is_unsafe,
                    is_async: f.is_async,
                    name: f.name.clone(),
                    params: f.params.clone(),
                    return_type: f.return_type.clone(),
                    span: f.span,
                });
            }
            Item::ExternFn(ef) => sig.extern_fns.push(ef.clone()),
            Item::Static(st) => {
                has_statics = true;
                sig.statics.push(CachedStaticSig {
                    name: st.name.clone(),
                    mutable: st.mutable,
                    ty: st.ty.clone(),
                    span: st.span,
                });
            }
            Item::TraitImpl(ti) => sig.trait_impls.push(ti.clone()),
            Item::Import(_)
            | Item::Const(_)
            | Item::Mod(_)
            | Item::TypeAlias(_)
            | Item::Enum(_)
            | Item::Trait(_)
            | Item::Impl(_)
            | Item::Effect(_) => {}
        }
    }

    (sig, fn_names, has_statics)
}

fn fingerprint_module_signature(sig: &CachedModuleSignature) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_usize(sig.structs.len());
    for s in &sig.structs {
        hash_struct_def_semantic(&mut h, s);
    }
    h.write_usize(sig.fn_sigs.len());
    for f in &sig.fn_sigs {
        let dummy_fn = FnDef {
            visibility: Visibility::Private,
            attrs: f.attrs.clone(),
            is_const: false,
            is_unsafe: f.is_unsafe,
            is_async: f.is_async,
            name: f.name.clone(),
            generics: Vec::new(),
            params: f.params.clone(),
            return_type: f.return_type.clone(),
            fails: Vec::new(),
            needs: Vec::new(),
            where_bounds: Vec::new(),
            body: Block {
                stmts: Vec::new(),
                tail_expr: None,
                span: Span::dummy(),
            },
            span: Span::dummy(),
        };
        hash_fn_sig_semantic(&mut h, &dummy_fn);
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
                id: 0,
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
    h.finish()
}

fn fingerprint_resolved_symbols(typed: &TypedProgram, diags: &[Diagnostic]) -> Fingerprint {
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
        let f = &typed.functions[name];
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

    h.write_fingerprint(fingerprint_diagnostics(diags));
    h.finish()
}

/// Resolves all module signatures in deterministic `topo_order` into a `TypedProgram` skeleton
/// (structs, function signatures, statics, trait impls) and returns any resolution/cycle diagnostics.
fn resolve_symbols_from_signatures(
    topo_order: &[ModuleId],
    module_paths: &HashMap<ModuleId, String>,
    signatures: &HashMap<ModuleId, CachedModuleSignature>,
) -> (TypedProgram, Vec<Diagnostic>) {
    let mut structs: HashMap<String, StructInfo> = HashMap::new();
    let mut struct_files: HashMap<String, String> = HashMap::new();
    let mut functions: HashMap<String, FnSig> = HashMap::new();
    let mut statics: HashMap<String, StaticInfo> = HashMap::new();
    let mut trait_impls: HashMap<(String, MarkerTrait), TraitImplInfo> = HashMap::new();
    let mut errors: Vec<Diagnostic> = Vec::new();

    // Pass 1a: register struct names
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
            }
        }
    }

    // Pass 1b: resolve struct field types
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };
        for s in &sig.structs {
            let mut resolved_fields = Vec::new();
            let mut field_spans = HashMap::new();
            for field in &s.fields {
                field_spans.insert(field.name.clone(), field.span);
                match ichor_typeck::resolve_type_expr(&field.ty, &structs) {
                    Ok(ty) => resolved_fields.push((field.name.clone(), ty)),
                    Err(e) => errors.push(e.with_file(file.clone())),
                }
            }
            if let Some(info) = structs.get_mut(&s.name) {
                info.fields = resolved_fields;
                info.field_spans = field_spans;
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

    // Pass 1c: resolve function signatures, extern fns, statics, and trait impls
    for &mid in topo_order {
        let file = module_paths.get(&mid).cloned().unwrap_or_default();
        let Some(sig) = signatures.get(&mid) else {
            continue;
        };

        for f in &sig.fn_sigs {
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
            let mut params = Vec::new();
            for p in &f.params {
                match ichor_typeck::resolve_type_expr(&p.ty, &structs) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => errors.push(e.with_file(file.clone())),
                }
            }
            let return_type = match &f.return_type {
                Some(rt) => match ichor_typeck::resolve_type_expr(rt, &structs) {
                    Ok(ty) => ty,
                    Err(e) => {
                        errors.push(e.with_file(file.clone()));
                        Type::Unit
                    }
                },
                None => Type::Unit,
            };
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
                match ichor_typeck::resolve_type_expr(&p.ty, &structs) {
                    Ok(ty) => params.push((p.name.clone(), p.mutable, ty)),
                    Err(e) => errors.push(e.with_file(file.clone())),
                }
            }
            let return_type = match &ef.return_type {
                Some(rt) => match ichor_typeck::resolve_type_expr(rt, &structs) {
                    Ok(ty) => ty,
                    Err(e) => {
                        errors.push(e.with_file(file.clone()));
                        Type::Unit
                    }
                },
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
            let ty = match ichor_typeck::resolve_type_expr(&st.ty, &structs) {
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
                    ty,
                    span: st.span,
                },
            );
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
            if trait_impls.contains_key(&key) {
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
            } else {
                trait_impls.insert(
                    key,
                    TraitImplInfo {
                        is_unsafe: ti.is_unsafe,
                        is_negative: ti.is_negative,
                        span: ti.span,
                    },
                );
            }
        }
    }

    (
        TypedProgram {
            structs,
            enums: HashMap::new(),
            functions,
            statics,
            trait_impls,
            expr_types: HashMap::new(),
            method_resolutions: HashMap::new(),
            lowered_program: None,
        },
        errors,
    )
}

/// Stateful incremental frontend session backed by the red-green `QueryRuntime`.
///
/// Can be reused in-memory across revisions OR hydrated from / persisted to a local disk cache.
pub struct IncrementalFrontend {
    runtime: QueryRuntime,
    compiler_version: String,
    path_to_id: RwLock<HashMap<String, ModuleId>>,
    id_to_path: RwLock<HashMap<ModuleId, String>>,
    next_module_id: AtomicU64,
    // Persistent across revisions / disk cache:
    module_imports: RwLock<HashMap<ModuleId, Vec<ModuleId>>>,
    module_signatures: RwLock<HashMap<ModuleId, CachedModuleSignature>>,
    module_fn_names: RwLock<HashMap<ModuleId, Vec<String>>>,
    module_has_statics: RwLock<HashMap<ModuleId, bool>>,
    // Ephemeral per-session parsed ASTs and typechecked expression maps (only populated for dirty modules!):
    parsed_asts: RwLock<HashMap<ModuleId, Arc<Program>>>,
    fn_expr_types: RwLock<HashMap<(ModuleId, String), HashMap<usize, Type>>>,
    // In-memory source overlays (e.g., unsaved editor buffers in ichor-lsp) consulted before disk:
    source_overlays: RwLock<HashMap<String, String>>,
}

impl IncrementalFrontend {
    /// Creates a fresh empty incremental frontend session.
    pub fn new(compiler_version: impl Into<String>) -> Self {
        Self {
            runtime: QueryRuntime::new(Revision(1)),
            compiler_version: compiler_version.into(),
            path_to_id: RwLock::new(HashMap::new()),
            id_to_path: RwLock::new(HashMap::new()),
            next_module_id: AtomicU64::new(1),
            module_imports: RwLock::new(HashMap::new()),
            module_signatures: RwLock::new(HashMap::new()),
            module_fn_names: RwLock::new(HashMap::new()),
            module_has_statics: RwLock::new(HashMap::new()),
            parsed_asts: RwLock::new(HashMap::new()),
            fn_expr_types: RwLock::new(HashMap::new()),
            source_overlays: RwLock::new(HashMap::new()),
        }
    }

    /// Loads an incremental frontend session from `cache_dir/query-cache.bin`.
    /// If the cache is missing, corrupt, or from a different compiler version, safely falls back
    /// to a clean session without panicking.
    pub fn load_or_new(cache_dir: &Path, compiler_version: &str) -> Self {
        let cache_path = cache_dir.join(CACHE_FILENAME);
        match load_disk_cache(&cache_path, compiler_version) {
            Ok(data) => {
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
                    runtime: QueryRuntime::from_loaded_memos(next_rev, data.memos, true, false),
                    compiler_version: compiler_version.to_string(),
                    path_to_id: RwLock::new(path_to_id),
                    id_to_path: RwLock::new(id_to_path),
                    next_module_id: AtomicU64::new(max_id + 1),
                    module_imports: RwLock::new(data.module_imports),
                    module_signatures: RwLock::new(data.module_signatures),
                    module_fn_names: RwLock::new(data.module_fn_names),
                    module_has_statics: RwLock::new(data.module_has_statics),
                    parsed_asts: RwLock::new(HashMap::new()),
                    fn_expr_types: RwLock::new(HashMap::new()),
                    source_overlays: RwLock::new(HashMap::new()),
                }
            }
            Err(CacheLoadError::NotFound) => Self::new(compiler_version),
            Err(_) => {
                let fresh = Self::new(compiler_version);
                fresh.runtime.mark_disk_cache_fallback();
                fresh
            }
        }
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
        let (_, key) = canonical_path_str(path);
        let raw = path.to_string_lossy();
        {
            let overlays = self.source_overlays.read().unwrap();
            if let Some(src) = overlays.get(&key).or_else(|| overlays.get(raw.as_ref())) {
                return Ok(src.clone());
            }
        }
        std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read `{}`: {}", path.display(), e))
    }

    /// Persists the current query dependency graph and fingerprints to `cache_dir/query-cache.bin`.
    pub fn save_to_dir(&self, cache_dir: &Path) -> Result<(), String> {
        let cache_path = cache_dir.join(CACHE_FILENAME);
        let modules: Vec<(ModuleId, String)> = self
            .id_to_path
            .read()
            .unwrap()
            .iter()
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        let data = DiskCacheData {
            compiler_version: self.compiler_version.clone(),
            revision: self.runtime.current_revision(),
            modules,
            memos: self.runtime.snapshot_memos(),
            module_imports: self.module_imports.read().unwrap().clone(),
            module_signatures: self.module_signatures.read().unwrap().clone(),
            module_fn_names: self.module_fn_names.read().unwrap().clone(),
            module_has_statics: self.module_has_statics.read().unwrap().clone(),
        };
        save_disk_cache(&cache_path, &data)
    }

    /// Advances the session to a new revision (for repeated in-memory incremental checks).
    pub fn next_revision(&self) {
        self.runtime.bump_revision();
        self.parsed_asts.write().unwrap().clear();
        self.fn_expr_types.write().unwrap().clear();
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

    /// Returns the canonical file path string for `mod_id`.
    pub fn module_path_str(&self, mod_id: ModuleId) -> Option<String> {
        self.id_to_path.read().unwrap().get(&mod_id).cloned()
    }

    /// Returns the resolved direct imports of `mod_id`.
    pub fn module_imports_of(&self, mod_id: ModuleId) -> Vec<ModuleId> {
        self.module_imports
            .read()
            .unwrap()
            .get(&mod_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the parsed AST for `mod_id`, lazily lexing and parsing it if it was green.
    pub fn ensure_parsed_ast_for_codegen(&self, mod_id: ModuleId) -> Option<Arc<Program>> {
        self.ensure_parsed_ast(mod_id)
    }

    /// Reconstructs the resolved global `TypedProgram` symbol skeleton (structs, function
    /// signatures, statics, trait impls) from cached module signatures without re-parsing files.
    pub fn build_resolved_symbols(&self, topo_order: &[ModuleId]) -> TypedProgram {
        let paths = self.id_to_path.read().unwrap();
        let sigs = self.module_signatures.read().unwrap();
        let (typed, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
        typed
    }

    /// Collects the per-expression type map for all functions in `mod_id`, reusing any
    /// `expr_types` already computed during `check_project` and lazily typechecking green
    /// functions only if their `.o` needs to be regenerated.
    pub fn collect_module_expr_types(
        &self,
        mod_id: ModuleId,
        typed: &TypedProgram,
    ) -> HashMap<usize, Type> {
        let mut combined = HashMap::new();
        let Some(prog) = self.ensure_parsed_ast(mod_id) else {
            return combined;
        };
        let cached_map = self.fn_expr_types.read().unwrap();
        let mut missing: Vec<&FnDef> = Vec::new();
        for item in &prog.items {
            if let Item::Function(f) = item {
                if let Some(et) = cached_map.get(&(mod_id, f.name.clone())) {
                    combined.extend(et.iter().map(|(&k, v)| (k, v.clone())));
                } else {
                    missing.push(f);
                }
            }
        }
        drop(cached_map);
        for f in missing {
            let (et, _) = ichor_typeck::check_single_fn(
                f,
                &typed.structs,
                &typed.functions,
                &typed.statics,
                &typed.trait_impls,
            );
            combined.extend(et);
        }
        combined
    }

    /// Returns `true` if any module in `topo_order` declares `extern` functions, `static` items,
    /// or `async fn` items (which require whole-program C backend or async state-machine lowering).
    pub fn has_non_cranelift_signatures(&self, topo_order: &[ModuleId]) -> bool {
        let sigs = self.module_signatures.read().unwrap();
        for &mid in topo_order {
            if let Some(sig) = sigs.get(&mid) {
                if !sig.extern_fns.is_empty() || !sig.statics.is_empty() {
                    return true;
                }
                if sig.fn_sigs.iter().any(|f| f.is_async) {
                    return true;
                }
            }
        }
        false
    }

    fn intern_module(&self, path: &Path) -> (ModuleId, String) {
        let (_, key_str) = canonical_path_str(path);
        if let Some(&id) = self.path_to_id.read().unwrap().get(&key_str) {
            return (id, key_str);
        }
        let mut p2i = self.path_to_id.write().unwrap();
        if let Some(&id) = p2i.get(&key_str) {
            return (id, key_str);
        }
        let id = ModuleId(self.next_module_id.fetch_add(1, Ordering::SeqCst) as u32);
        p2i.insert(key_str.clone(), id);
        self.id_to_path.write().unwrap().insert(id, key_str.clone());
        (id, key_str)
    }

    fn module_path(&self, id: ModuleId) -> String {
        self.id_to_path
            .read()
            .unwrap()
            .get(&id)
            .cloned()
            .unwrap_or_default()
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
        let file_str = self.module_path(mod_id);
        let file_path = PathBuf::from(&file_str);

        // 1. Input query: FileSource(mod_id)
        let (source_opt, src_fp, _src_changed_at) = match validate_ichor_extension(&file_path)
            .and_then(|()| self.read_source(&file_path)) {
            Ok(src) => {
                let fp = fingerprint_bytes(src.as_bytes());
                let (changed_at, _unchanged) =
                    self.runtime.set_file_source_fingerprint(mod_id, fp, Vec::new());
                (Some(src), fp, changed_at)
            }
            Err(err_msg) => {
                let diag =
                    Diagnostic::error("E0123", err_msg, Span::dummy()).with_file(file_str.clone());
                let fp = fingerprint_diagnostics(std::slice::from_ref(&diag));
                let (changed_at, _) =
                    self.runtime
                        .set_file_source_fingerprint(mod_id, fp, vec![diag]);
                (None, fp, changed_at)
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
            if let Some(cached_imps) = self.module_imports.read().unwrap().get(&mod_id).cloned() {
                return Ok(cached_imps);
            }
        }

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
            self.module_imports.write().unwrap().insert(mod_id, Vec::new());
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
                let (prog, _next_id, errs) = ichor_parser::parse_lossy_with_id_offset(&tokens, 0);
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
        self.parsed_asts
            .write()
            .unwrap()
            .insert(mod_id, Arc::clone(&prog_arc));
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
                            let mod_seg = [m.name.clone()];
                            if let Ok(target_path) = resolver(&file_path, &mod_seg, m.span) {
                                let (target_id, _) = self.intern_module(&target_path);
                                if !imps.contains(&target_id) {
                                    imps.push(target_id);
                                }
                            }
                        }
                        _ => {}
                    }
                }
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
        self.module_imports
            .write()
            .unwrap()
            .insert(mod_id, resolved_imports.clone());
        self.runtime.record_execution(
            QueryKey::ModuleImports(mod_id),
            imports_fp,
            import_deps,
            import_diags,
            0,
        );

        Ok(resolved_imports)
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
            if self.module_signatures.read().unwrap().contains_key(&mod_id) {
                return Ok(ch);
            }
        }

        let ((sig, fn_names, has_statics), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));
            let prog = self.parsed_asts.read().unwrap().get(&mod_id).cloned();
            if let Some(p) = prog {
                Ok(extract_module_signature(&p))
            } else {
                Ok((CachedModuleSignature::default(), Vec::new(), false))
            }
        })?;

        let sig_fp = fingerprint_module_signature(&sig);
        self.module_signatures.write().unwrap().insert(mod_id, sig);
        self.module_fn_names
            .write()
            .unwrap()
            .insert(mod_id, fn_names);
        self.module_has_statics
            .write()
            .unwrap()
            .insert(mod_id, has_statics);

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
    ) -> Result<(Revision, Option<Arc<TypedProgram>>), QueryCycleError> {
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

        let ((typed, diags), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            for &m in topo_order {
                QueryRuntime::record_dependency(QueryKey::ModuleSignature(m));
            }
            let paths = self.id_to_path.read().unwrap();
            let sigs = self.module_signatures.read().unwrap();
            Ok(resolve_symbols_from_signatures(topo_order, &paths, &sigs))
        })?;

        let fp = fingerprint_resolved_symbols(&typed, &diags);
        let (changed_at, _early_cutoff) =
            self.runtime.record_execution(key, fp, deps, diags, 0);
        Ok((changed_at, Some(Arc::new(typed))))
    }

    /// Ensures the parsed AST for `mod_id` is available in memory (lazily parsing if needed).
    fn ensure_parsed_ast(&self, mod_id: ModuleId) -> Option<Arc<Program>> {
        if let Some(ast) = self.parsed_asts.read().unwrap().get(&mod_id).cloned() {
            return Some(ast);
        }
        let file_str = self.module_path(mod_id);
        let src = self.read_source(Path::new(&file_str)).ok()?;
        let (toks, _) = ichor_lexer::lex_lossy(&src);
        let (prog, _, _) = ichor_parser::parse_lossy_with_id_offset(&toks, 0);
        let arc = Arc::new(prog);
        self.parsed_asts
            .write()
            .unwrap()
            .insert(mod_id, Arc::clone(&arc));
        Some(arc)
    }

    /// Executes or verifies `FnBodyAst(mod_id, fn_name)` with semantic body fingerprinting.
    fn query_fn_body_ast(
        &self,
        mod_id: ModuleId,
        fn_name: &str,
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
            let ast = self.ensure_parsed_ast(mod_id);
            if let Some(prog) = ast {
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
        Ok((changed_at, span_start))
    }

    /// Executes or verifies `TypecheckFnBody(mod_id, fn_name)` (typeck + borrowck).
    fn query_typecheck_fn_body(
        &self,
        entry_id: ModuleId,
        mod_id: ModuleId,
        fn_name: &str,
        topo_order: &[ModuleId],
        shared_symbols: &RwLock<Option<Arc<TypedProgram>>>,
        typeck_us: &AtomicU64,
        borrowck_us: &AtomicU64,
    ) -> Result<(), QueryCycleError> {
        let (_, fn_span_start) = self.query_fn_body_ast(mod_id, fn_name)?;
        let key = QueryKey::TypecheckFnBody(mod_id, fn_name.to_string());

        // If the previous memo had non-empty diagnostics and the function's byte offset shifted,
        // force re-execution so diagnostic spans remain byte-exact.
        let span_invalidated = self
            .runtime
            .get_memo(&key)
            .map(|m| !m.diagnostics.is_empty() && m.extra_span_start != fn_span_start)
            .unwrap_or(false);

        if !span_invalidated {
            let verify_dep = |dep: &QueryKey| -> Result<Revision, QueryCycleError> {
                Ok(self
                    .runtime
                    .get_memo(dep)
                    .map(|m| m.changed_at)
                    .unwrap_or(self.runtime.current_revision()))
            };
            if self.runtime.try_mark_green(&key, &verify_dep)?.is_some() {
                return Ok(());
            }
        }

        // RED: lazily ensure resolved TypedProgram skeleton is built in memory
        let existing_symbols = shared_symbols.read().unwrap().clone();
        let symbols_arc = if let Some(s) = existing_symbols {
            s
        } else {
            let mut guard = shared_symbols.write().unwrap();
            if let Some(s) = guard.clone() {
                s
            } else {
                let paths = self.id_to_path.read().unwrap();
                let sigs = self.module_signatures.read().unwrap();
                let (typed, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
                let arc = Arc::new(typed);
                *guard = Some(Arc::clone(&arc));
                arc
            }
        };

        let file_str = self.module_path(mod_id);
        let (diags, deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::NameResolution(entry_id));
            QueryRuntime::record_dependency(QueryKey::FnBodyAst(mod_id, fn_name.to_string()));

            let Some(prog) = self.ensure_parsed_ast(mod_id) else {
                return Ok(Vec::new());
            };
            let Some(fn_def) = prog.items.iter().find_map(|it| match it {
                Item::Function(f) if f.name == fn_name => Some(f),
                _ => None,
            }) else {
                return Ok(Vec::new());
            };

            let t_tc = Instant::now();
            let (expr_types, tc_errs) = ichor_typeck::check_single_fn(
                fn_def,
                &symbols_arc.structs,
                &symbols_arc.functions,
                &symbols_arc.statics,
                &symbols_arc.trait_impls,
            );
            typeck_us.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);

            let t_bc = Instant::now();
            let bc_errs = ichor_borrowck::check_single_fn_borrows_with_expr_types(
                fn_def,
                &symbols_arc,
                &expr_types,
            );
            borrowck_us.fetch_add(t_bc.elapsed().as_micros() as u64, Ordering::Relaxed);

            self.fn_expr_types
                .write()
                .unwrap()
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
        Ok(())
    }

    /// Executes or verifies `TypecheckModuleStatics(mod_id)`.
    fn query_typecheck_statics(
        &self,
        entry_id: ModuleId,
        mod_id: ModuleId,
        topo_order: &[ModuleId],
        shared_symbols: &RwLock<Option<Arc<TypedProgram>>>,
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
        if self.runtime.try_mark_green(&key, &verify_dep)?.is_some() {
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
                let paths = self.id_to_path.read().unwrap();
                let sigs = self.module_signatures.read().unwrap();
                let (typed, _) = resolve_symbols_from_signatures(topo_order, &paths, &sigs);
                let arc = Arc::new(typed);
                *guard = Some(Arc::clone(&arc));
                arc
            }
        };

        let file_str = self.module_path(mod_id);
        let ((fp, diags), deps) = QueryRuntime::with_query_frame(key.clone(), || {
            QueryRuntime::record_dependency(QueryKey::NameResolution(entry_id));
            QueryRuntime::record_dependency(QueryKey::ParseModule(mod_id));

            let Some(prog) = self.ensure_parsed_ast(mod_id) else {
                return Ok((Fingerprint::ZERO, Vec::new()));
            };
            let mut h = Hasher128::new();
            let mut diags = Vec::new();
            let t_tc = Instant::now();
            for item in &prog.items {
                if let Item::Static(st) = item {
                    h.write_fingerprint(fingerprint_static_init(st));
                    let (_et, errs) = ichor_typeck::check_single_static(
                        st,
                        &symbols_arc.structs,
                        &symbols_arc.functions,
                        &symbols_arc.statics,
                        &symbols_arc.trait_impls,
                    );
                    for d in errs {
                        diags.push(d.with_file(file_str.clone()));
                    }
                }
            }
            typeck_us.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);
            h.write_fingerprint(fingerprint_diagnostics(&diags));
            Ok((h.finish(), diags))
        })?;

        self.runtime.record_execution(key, fp, deps, diags, 0);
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
        let lex_us = AtomicU64::new(0);
        let parse_us = AtomicU64::new(0);
        let typeck_us = AtomicU64::new(0);
        let borrowck_us = AtomicU64::new(0);

        let (entry_id, _) = self.intern_module(entry_path);

        // Phase 1: Parallel BFS module discovery + FileSource / Lex / Parse / ModuleImports
        let mut discovered: HashSet<ModuleId> = HashSet::new();
        discovered.insert(entry_id);
        let mut frontier: Vec<ModuleId> = vec![entry_id];

        while !frontier.is_empty() {
            let next_imports: Vec<(ModuleId, Vec<ModuleId>)> =
                if opts.parallel && frontier.len() > 1 {
                    let num_threads = std::thread::available_parallelism()
                        .map(|n| n.get())
                        .unwrap_or(1)
                        .min(frontier.len());
                    let chunk_size = (frontier.len() + num_threads - 1) / num_threads;
                    std::thread::scope(|scope| {
                        let handles: Vec<_> = frontier
                            .chunks(chunk_size)
                            .map(|chunk| {
                                let lex_ref = &lex_us;
                                let parse_ref = &parse_us;
                                scope.spawn(move || {
                                    let mut out = Vec::with_capacity(chunk.len());
                                    for &mid in chunk {
                                        let imps = self
                                            .process_module_parse_and_imports(
                                                mid, resolver, lex_ref, parse_ref,
                                            )
                                            .unwrap_or_default();
                                        out.push((mid, imps));
                                    }
                                    out
                                })
                            })
                            .collect();
                        handles
                            .into_iter()
                            .flat_map(|h| h.join().unwrap())
                            .collect()
                    })
                } else {
                    frontier
                        .iter()
                        .map(|&mid| {
                            let imps = self
                                .process_module_parse_and_imports(
                                    mid, resolver, &lex_us, &parse_us,
                                )
                                .unwrap_or_default();
                            (mid, imps)
                        })
                        .collect()
                };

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
            let imports_map = self.module_imports.read().unwrap();
            let paths_map = self.id_to_path.read().unwrap();
            let mut visited: HashSet<ModuleId> = HashSet::new();
            let mut active: Vec<ModuleId> = Vec::new();

            fn dfs_topo(
                mid: ModuleId,
                imports_map: &HashMap<ModuleId, Vec<ModuleId>>,
                paths_map: &HashMap<ModuleId, String>,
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
                        .map(|id| paths_map.get(id).cloned().unwrap_or_default())
                        .collect();
                    let cur_path = paths_map.get(&mid).cloned().unwrap_or_default();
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
                if let Some(deps) = imports_map.get(&mid) {
                    for &dep in deps {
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
                &imports_map,
                &paths_map,
                &mut visited,
                &mut active,
                &mut topo_order,
                &mut cycle_diags,
            );
        }

        // Phase 2: Parallel ModuleSignature extraction (early cutoff on body-only edits)
        if opts.parallel && topo_order.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(topo_order.len());
            let chunk_size = (topo_order.len() + num_threads - 1) / num_threads;
            std::thread::scope(|scope| {
                let handles: Vec<_> = topo_order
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
            for &mid in &topo_order {
                let _ = self.query_module_signature(mid);
            }
        }

        // Check whether any module in the project uses normative language features
        // (enums, traits, impl blocks, effects, type aliases, consts, inline mods,
        // generics, fails/needs clauses, etc.). If so, delegate semantic checking to
        // the full-program normative typechecker + borrowchecker.
        let mut uses_normative = false;
        let mut merged_items = Vec::new();
        for &mid in &topo_order {
            if let Some(prog) = self.ensure_parsed_ast(mid) {
                if program_uses_normative_features(&prog) {
                    uses_normative = true;
                }
                merged_items.extend(prog.items.iter().cloned());
            }
        }

        if uses_normative {
            let merged_prog = if topo_order.len() > 1 {
                let mut next_expr_id = 0usize;
                let mut reindexed_items = Vec::new();
                for &mid in &topo_order {
                    if let Ok(src) = self.read_source(Path::new(&self.module_path(mid))) {
                        let (tokens, _) = ichor_lexer::lex_lossy(&src);
                        let (prog, updated_id, _) =
                            ichor_parser::parse_lossy_with_id_offset(&tokens, next_expr_id);
                        next_expr_id = updated_id;
                        reindexed_items.extend(prog.items);
                    }
                }
                Program {
                    items: reindexed_items,
                }
            } else {
                Program {
                    items: merged_items,
                }
            };
            let entry_file = self.module_path(entry_id);
            let t_tc = Instant::now();
            let (typed, tc_errs) = ichor_typeck::check_program_lossy(&merged_prog);
            typeck_us.fetch_add(t_tc.elapsed().as_micros() as u64, Ordering::Relaxed);

            let t_bc = Instant::now();
            let bc_errs = match ichor_borrowck::check_borrows(&merged_prog, &typed) {
                Ok(()) => Vec::new(),
                Err(errs) => errs,
            };
            borrowck_us.fetch_add(t_bc.elapsed().as_micros() as u64, Ordering::Relaxed);

            let mut collector =
                DiagnosticCollector::with_max_errors_per_file(opts.max_errors_per_file);
            for &mid in &topo_order {
                for key in [
                    QueryKey::FileSource(mid),
                    QueryKey::LexModule(mid),
                    QueryKey::ParseModule(mid),
                    QueryKey::ModuleImports(mid),
                ] {
                    if let Some(memo) = self.runtime.get_memo(&key) {
                        collector.extend(memo.diagnostics);
                    }
                }
            }
            collector.extend(cycle_diags);
            for d in tc_errs {
                collector.push(d.with_file(entry_file.clone()));
            }
            for d in bc_errs {
                collector.push(d.with_file(entry_file.clone()));
            }

            let diagnostics = collector.finalize();
            let stats = self.runtime.snapshot_stats();

            let paths_map = self.id_to_path.read().unwrap();
            let mut module_files = Vec::with_capacity(topo_order.len());
            let mut module_ids = HashMap::with_capacity(topo_order.len());
            for &mid in &topo_order {
                if let Some(p) = paths_map.get(&mid) {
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

            return FrontendCheckOutput {
                diagnostics,
                timings,
                stats,
                module_files,
                module_ids,
                entry_id,
                topo_order,
            };
        }

        // Phase 3: NameResolution (depends only on ModuleSignature fingerprints!)
        let (_nr_changed_at, initial_symbols) = self
            .query_name_resolution(entry_id, &topo_order)
            .unwrap_or((self.runtime.current_revision(), None));
        let shared_symbols = RwLock::new(initial_symbols);

        // Phase 4: Parallel per-function TypecheckFnBody (+ borrowck) and static checks
        let mut fn_work: Vec<(ModuleId, String)> = Vec::new();
        let mut static_work: Vec<ModuleId> = Vec::new();
        {
            let fn_names_map = self.module_fn_names.read().unwrap();
            let has_statics_map = self.module_has_statics.read().unwrap();
            for &mid in &topo_order {
                if let Some(names) = fn_names_map.get(&mid) {
                    for name in names {
                        fn_work.push((mid, name.clone()));
                    }
                }
                if has_statics_map.get(&mid).copied().unwrap_or(false) {
                    static_work.push(mid);
                }
            }
        }

        if opts.parallel && fn_work.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(fn_work.len());
            let chunk_size = (fn_work.len() + num_threads - 1) / num_threads;
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for chunk in fn_work.chunks(chunk_size) {
                    let topo_ref = &topo_order;
                    let sym_ref = &shared_symbols;
                    let tc_ref = &typeck_us;
                    let bc_ref = &borrowck_us;
                    handles.push(scope.spawn(move || {
                        for (mid, fname) in chunk {
                            let _ = self.query_typecheck_fn_body(
                                entry_id, *mid, fname, topo_ref, sym_ref, tc_ref, bc_ref,
                            );
                        }
                    }));
                }
                for h in handles {
                    h.join().unwrap();
                }
            });
        } else {
            for (mid, fname) in &fn_work {
                let _ = self.query_typecheck_fn_body(
                    entry_id,
                    *mid,
                    fname,
                    &topo_order,
                    &shared_symbols,
                    &typeck_us,
                    &borrowck_us,
                );
            }
        }

        for mid in &static_work {
            let _ = self.query_typecheck_statics(
                entry_id,
                *mid,
                &topo_order,
                &shared_symbols,
                &typeck_us,
            );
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
        for (mid, fname) in &fn_work {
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

        let paths_map = self.id_to_path.read().unwrap();
        let mut module_files = Vec::with_capacity(topo_order.len());
        let mut module_ids = HashMap::with_capacity(topo_order.len());
        for &mid in &topo_order {
            if let Some(p) = paths_map.get(&mid) {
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

        FrontendCheckOutput {
            diagnostics,
            timings,
            stats,
            entry_id,
            topo_order,
            module_files,
            module_ids,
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
            let imports_map = self.module_imports.read().unwrap();
            let paths_map = self.id_to_path.read().unwrap();
            let mut visited: HashSet<ModuleId> = HashSet::new();
            let mut active: Vec<ModuleId> = Vec::new();

            fn dfs_topo(
                mid: ModuleId,
                imports_map: &HashMap<ModuleId, Vec<ModuleId>>,
                paths_map: &HashMap<ModuleId, String>,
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
                        .map(|id| paths_map.get(id).cloned().unwrap_or_default())
                        .collect();
                    let cur_path = paths_map.get(&mid).cloned().unwrap_or_default();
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
                if let Some(deps) = imports_map.get(&mid) {
                    for &dep in deps {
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
                &imports_map,
                &paths_map,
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

        let paths_map = self.id_to_path.read().unwrap();
        let module_files: Vec<PathBuf> = topo_order
            .iter()
            .filter_map(|mid| paths_map.get(mid).map(PathBuf::from))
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
