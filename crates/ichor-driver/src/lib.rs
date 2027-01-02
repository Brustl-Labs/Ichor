pub mod fmt;
pub mod guide;
pub mod inspect;
pub mod scaffold;
pub mod test_runner;

#[cfg(any(
    feature = "backend-native",
    all(feature = "backend-cranelift", feature = "backend-c")
))]
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(any(
    feature = "backend-native",
    all(feature = "backend-cranelift", feature = "backend-c")
))]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(any(
    feature = "backend-native",
    all(feature = "backend-cranelift", feature = "backend-c")
))]
use std::sync::Arc;
use std::time::{Instant, SystemTime};

pub use fmt::{
    format_path, format_path_with_config, format_source, format_source_with_config, FormatConfig,
    FormatReport,
};

pub use guide::{
    find_guide, list_guides, parse_guide_sections, render_guide_json, render_guide_list_json,
    render_guide_list_text, render_guide_text, unknown_guide_error, GuideSection, GuideTopic,
    EMBEDDED_GUIDES,
};
pub use inspect::{
    extract_leading_doc_comment, locate_std_dir, locate_trusted_std_dir, map_target,
    render_map_json, render_map_text, render_show_json, render_show_text, show_symbol, MapReport,
    ModuleMapEntry, ShowReport, SymbolInfo, SymbolKind, SymbolSpanInfo,
};
pub use scaffold::{
    format_new_project_summary, scaffold_new_project, NewProjectOptions, NewProjectResult,
    ScaffoldMode,
};
pub use test_runner::{
    render_test_report_json, render_test_report_pretty, run_tests, TestCaseResult, TestCaseStatus,
    TestOutputFormat, TestRunError, TestRunOptions, TestRunReport, TestRunSummary, TestTarget,
};

use ichor_ast::{Item, Program};
pub use ichor_codegen::{
    command_output, command_spawn, command_status, default_link_threads, disabled_backend_error,
    discover_linker_with_lookup, emit_fallback_warning_once, is_etxtbsy,
    mir_uses_c_runtime_intrinsics, parse_target_feature, resolve_linker, retry_on_etxtbsy,
    select_backend_for_target, Backend, CodegenOptions, CodegenResult, ExecCommandExt,
    ExternalFnSig, LinkOptions, LinkerKind, LtoMode, PgoMode, ResolvedLinker, SanitizerMode,
    TargetConfig, TargetPlatform, DEFAULT_ETXTBSY_MAX_ATTEMPTS, LINKER_ENV_VAR,
};
#[cfg(feature = "backend-c")]
pub use ichor_codegen::compile_module_to_object_via_c;
#[cfg(feature = "backend-cranelift")]
pub use ichor_codegen::{
    compile_module_to_object, cranelift_supports_mir, link_objects_via_cranelift,
    link_objects_via_cranelift_with_runtimes,
};
#[cfg(feature = "backend-native")]
pub use ichor_codegen::{
    compile_module_artifact, link_module_artifacts_to_file, native_host_supported,
    native_supports_mir, native_supports_target_arch_os, validate_native_target,
    validate_native_target_for_arch_os, NativeModuleArtifact,
};
pub use ichor_manifest::{
    active_toolchain_version, discover_manifest, discover_source_files, format_audit_report,
    is_ichor_source_path, load_source_file, pkg_add, pkg_audit, pkg_fetch, pkg_info, pkg_init,
    pkg_lock, pkg_login, pkg_publish, pkg_remove, pkg_update, pkg_why, toolchain_install,
    toolchain_pin, toolchain_show, toolchain_verify, validate_source_path, AddOptions,
    BuildSection, CapabilitySet, HostCapability, Lockfile, Manifest, PackageGraph, PublishOptions,
    ResolveOptions, ResolvedPackage, TargetSpec, LOCKFILE_FILENAME, MANIFEST_FILENAME,
    SOURCE_EXTENSION,
};
pub use ichor_query::{
    check_project_incremental, fingerprint_bytes, Fingerprint, FrontendCheckOptions,
    FrontendCheckOutput, Hasher128, IncrementalFrontend, LoweredModuleCodegen, ModuleId, QueryKey,
    QueryStats,
};
pub use ichor_span::{
    collect_and_sort, render_diagnostics_with_format, ColorMode, Diagnostic, DiagnosticCollector,
    OutputFormat, RenderOptions, Span, DEFAULT_MAX_ERRORS_PER_FILE,
};

/// Options controlling static checking and diagnostic collection.
#[derive(Debug, Clone)]
pub struct CheckOptions {
    pub max_errors_per_file: usize,
}

impl Default for CheckOptions {
    fn default() -> Self {
        Self {
            max_errors_per_file: DEFAULT_MAX_ERRORS_PER_FILE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmitKind {
    Binary,
    Tokens,
    Ast,
    Mir,
    Layout,
    C,
    LlvmIr,
    Clif,
}

#[derive(Debug, Clone)]
pub struct CompileOptions {
    pub backend: Backend,
    pub opt_level: u8,
    pub emit: EmitKind,
    pub output_path: Option<PathBuf>,
    pub cache_dir: Option<PathBuf>,
    pub lto: LtoMode,
    pub pgo: PgoMode,
    pub target: TargetConfig,
    /// Optional explicit linker override (`--linker=<name|path>`).
    /// Precedence: CLI `--linker` > `ICHOR_LINKER` env var > `ichor.toml` `[build].linker` > auto.
    pub linker: Option<String>,
    /// Optional C-backend sanitizer instrumentation profile (ASan, UBSan, ASan+UBSan, TSan).
    pub sanitizer: SanitizerMode,
    /// Optional explicit integer overflow-check override (`None` = enabled when `opt_level == 0`).
    pub overflow_checks: Option<bool>,
    /// When `false` (default for `ichor build`/`ichor run`), `#[test]` functions and
    /// test-only imports (`#[cfg(test)]`/`#[test]`) are stripped from compiled outputs.
    pub test_mode: bool,
    /// External C/POSIX linker flags (`-L`, `-l`, `--link-arg`) for FFI interop.
    pub link_options: ichor_codegen::LinkOptions,
}

impl CompileOptions {
    /// Returns `true` when integer arithmetic overflow traps are active.
    pub fn overflow_checks_enabled(&self) -> bool {
        self.overflow_checks.unwrap_or(self.opt_level == 0)
    }
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            opt_level: 0,
            emit: EmitKind::Binary,
            output_path: None,
            cache_dir: None,
            lto: LtoMode::None,
            pgo: PgoMode::None,
            target: TargetConfig::default(),
            linker: None,
            sanitizer: SanitizerMode::None,
            overflow_checks: None,
            test_mode: false,
            link_options: ichor_codegen::LinkOptions::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct PhaseTimings {
    pub lex_us: u128,
    pub parse_us: u128,
    pub typeck_us: u128,
    pub borrowck_us: u128,
    pub mir_us: u128,
    pub codegen_us: u128,
    pub link_us: u128,
    pub linker_used: Option<String>,
    pub total_us: u128,
    pub cache_hit: bool,
    pub modules_cached: usize,
    pub modules_recompiled: usize,
}

impl PhaseTimings {
    pub fn format_summary(&self) -> String {
        if self.cache_hit {
            return format!(
                "timings: total={:.3}ms (incremental cache hit)",
                self.total_us as f64 / 1000.0
            );
        }
        let mod_suffix = if self.modules_cached + self.modules_recompiled > 0 {
            format!(
                " (modules: cached={} recompiled={})",
                self.modules_cached, self.modules_recompiled
            )
        } else {
            String::new()
        };
        if let Some(ref linker) = self.linker_used {
            return format!(
                "timings: lex={:.3}ms parse={:.3}ms typeck={:.3}ms borrowck={:.3}ms mir={:.3}ms codegen={:.3}ms link={:.3}ms (linker={}) total={:.3}ms{}",
                self.lex_us as f64 / 1000.0,
                self.parse_us as f64 / 1000.0,
                self.typeck_us as f64 / 1000.0,
                self.borrowck_us as f64 / 1000.0,
                self.mir_us as f64 / 1000.0,
                self.codegen_us as f64 / 1000.0,
                self.link_us as f64 / 1000.0,
                linker,
                self.total_us as f64 / 1000.0,
                mod_suffix,
            );
        }
        format!(
            "timings: lex={:.3}ms parse={:.3}ms typeck={:.3}ms borrowck={:.3}ms mir={:.3}ms codegen={:.3}ms total={:.3}ms{}",
            self.lex_us as f64 / 1000.0,
            self.parse_us as f64 / 1000.0,
            self.typeck_us as f64 / 1000.0,
            self.borrowck_us as f64 / 1000.0,
            self.mir_us as f64 / 1000.0,
            self.codegen_us as f64 / 1000.0,
            self.total_us as f64 / 1000.0,
            mod_suffix,
        )
    }
}

#[derive(Debug, Clone)]
pub struct CompileResult {
    pub emitted_text: Option<String>,
    pub output_binary: Option<PathBuf>,
    pub backend_used: Option<Backend>,
    pub timings: PhaseTimings,
}

/// Per-item provenance tracking for capability enforcement and multi-file diagnostics.
#[derive(Debug, Clone)]
pub(crate) struct ItemOrigin {
    pub(crate) file_path: String,
    pub(crate) is_std: bool,
    pub(crate) loaded_via_mod: bool,
    pub(crate) mod_name: Option<String>,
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

/// Prepends built-in `Option<T>` and `Result<T, E>` enums unless already declared in the program.
pub(crate) fn inject_builtin_prelude(program: &mut Program, origins: Option<&mut Vec<ItemOrigin>>) {
    let has_option = program
        .items
        .iter()
        .any(|it| matches!(it, Item::Enum(e) if e.name == "Option"));
    let has_result = program
        .items
        .iter()
        .any(|it| matches!(it, Item::Enum(e) if e.name == "Result"));
    if has_option && has_result {
        return;
    }
    let Ok(tokens) = ichor_lexer::lex(BUILTIN_PRELUDE_SRC) else {
        return;
    };
    let Ok(prelude_prog) =
        ichor_parser::parse_with_module_id(&tokens, ichor_ast::ModuleId::PRELUDE)
    else {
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
    let count = to_prepend.len();
    let old_items = std::mem::take(&mut program.items);
    program.items = to_prepend;
    program.items.extend(old_items);
    if let Some(origs) = origins {
        let old_origs = std::mem::take(origs);
        for _ in 0..count {
            origs.push(ItemOrigin {
                file_path: "<std/prelude>".to_string(),
                is_std: true,
                loaded_via_mod: false,
                mod_name: None,
            });
        }
        origs.extend(old_origs);
    }
}

pub(crate) fn resolve_mod_path(
    current_file: &Path,
    mod_name: &str,
    span: Span,
) -> Result<PathBuf, Diagnostic> {
    let base_dir = current_file.parent().unwrap_or_else(|| Path::new("."));
    let direct = base_dir.join(format!("{}.{}", mod_name, SOURCE_EXTENSION));
    if direct.is_file() {
        return Ok(direct);
    }
    let nested = base_dir
        .join(mod_name)
        .join(format!("mod.{}", SOURCE_EXTENSION));
    if nested.is_file() {
        return Ok(nested);
    }
    Err(Diagnostic::error(
        "E0121",
        format!(
            "module `{}` not found (looked for `{}` and `{}`)",
            mod_name,
            direct.display(),
            nested.display()
        ),
        span,
    )
    .with_file(current_file.display().to_string()))
}

pub(crate) fn resolve_import_path_flexible(
    current_file: &Path,
    path: &[String],
    span: Span,
    graph: Option<&PackageGraph>,
) -> Result<PathBuf, Diagnostic> {
    if let Ok(p) = resolve_import_path(current_file, path, span, graph) {
        return Ok(p);
    }
    if path.len() >= 2 {
        if let Ok(p) = resolve_import_path(current_file, &path[..path.len() - 1], span, graph) {
            return Ok(p);
        }
    }
    resolve_import_path(current_file, path, span, graph)
}

/// Enforces `pub` visibility for items defined in `mod`-loaded submodules (`E0265`).
fn check_module_visibility(
    ast: &Program,
    origins: &[ItemOrigin],
) -> Result<(), Vec<Diagnostic>> {
    // Map item name -> list of (defining_file_path, mod_name) for private items in `mod`-loaded files.
    let mut private_items: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // Track all known `mod_name` values so `mod_name::pub_item` is never confused with a private item named `mod_name`.
    let mut known_mod_names: HashSet<String> = HashSet::new();
    // Track top-level item names defined in each file so same-file definitions are never flagged as external private items.
    let mut defined_in_file: HashMap<String, HashSet<String>> = HashMap::new();

    for (item, origin) in ast.items.iter().zip(origins.iter()) {
        if let Some(mname) = &origin.mod_name {
            known_mod_names.insert(mname.clone());
        }
        let item_name_and_priv: Option<(&str, bool)> = match item {
            Item::Function(f) => Some((&f.name, f.visibility == ichor_ast::Visibility::Private)),
            Item::Struct(s) => Some((&s.name, s.visibility == ichor_ast::Visibility::Private)),
            Item::Enum(e) => Some((&e.name, e.visibility == ichor_ast::Visibility::Private)),
            Item::Static(st) => Some((&st.name, st.visibility == ichor_ast::Visibility::Private)),
            Item::Const(c) => Some((&c.name, c.visibility == ichor_ast::Visibility::Private)),
            Item::Effect(eff) => {
                Some((&eff.name, eff.visibility == ichor_ast::Visibility::Private))
            }
            Item::Trait(tr) => Some((&tr.name, tr.visibility == ichor_ast::Visibility::Private)),
            Item::TypeAlias(ta) => {
                Some((&ta.name, ta.visibility == ichor_ast::Visibility::Private))
            }
            Item::ExternFn(ef) => Some((&ef.name, false)),
            Item::Impl(_) | Item::TraitImpl(_) | Item::Mod(_) | Item::Import(_) => None,
        };

        if let Some((name, is_private)) = item_name_and_priv {
            defined_in_file
                .entry(origin.file_path.clone())
                .or_default()
                .insert(name.to_string());
            if origin.loaded_via_mod && !origin.is_std && is_private {
                let mod_name = origin
                    .mod_name
                    .clone()
                    .unwrap_or_else(|| origin.file_path.clone());
                private_items
                    .entry(name.to_string())
                    .or_default()
                    .push((origin.file_path.clone(), mod_name));
            }
        }
    }

    if private_items.is_empty() {
        return Ok(());
    }

    struct VisibilityChecker<'a> {
        caller_file: &'a str,
        private_items: &'a HashMap<String, Vec<(String, String)>>,
        known_mod_names: &'a HashSet<String>,
        defined_in_file: &'a HashMap<String, HashSet<String>>,
        scopes: Vec<HashSet<String>>,
        errors: &'a mut Vec<Diagnostic>,
    }

    impl<'a> VisibilityChecker<'a> {
        fn push_scope(&mut self) {
            self.scopes.push(HashSet::new());
        }

        fn pop_scope(&mut self) {
            self.scopes.pop();
        }

        fn bind(&mut self, name: String) {
            if let Some(scope) = self.scopes.last_mut() {
                scope.insert(name);
            }
        }

        fn is_bound(&self, name: &str) -> bool {
            self.scopes.iter().rev().any(|s| s.contains(name))
        }

        fn emit_e0265(&mut self, name: &str, mod_name: &str, span: Span) {
            self.errors.push(
                Diagnostic::error(
                    "E0265",
                    format!("item `{}` is private in module `{}`", name, mod_name),
                    span,
                )
                .with_file(self.caller_file.to_string())
                .with_note(
                    "mark it `pub` to access it from outside its defining module",
                    None,
                ),
            );
        }

        fn check_ref(&mut self, name: &str, span: Span) {
            if self
                .defined_in_file
                .get(self.caller_file)
                .is_some_and(|names| names.contains(name))
            {
                return;
            }
            if let Some(entries) = self.private_items.get(name) {
                if let Some((_def_file, mod_name)) = entries
                    .iter()
                    .find(|(def_file, _)| def_file != self.caller_file)
                {
                    let mod_name = mod_name.clone();
                    self.emit_e0265(name, &mod_name, span);
                }
            }
        }

        fn check_qualified_item(&mut self, mod_prefix: &str, name: &str, span: Span) -> bool {
            if let Some(entries) = self.private_items.get(name) {
                if let Some((_def_file, mod_name)) = entries
                    .iter()
                    .find(|(def_file, m)| m == mod_prefix && def_file != self.caller_file)
                {
                    let mod_name = mod_name.clone();
                    self.emit_e0265(name, &mod_name, span);
                    return true;
                }
            }
            false
        }

        /// Checks paths whose terminal segment names an item (types, effects in `needs`/`provide`, trait bounds).
        fn check_path_ref(&mut self, segments: &[String], span: Span) {
            match segments.len() {
                0 => {}
                1 => self.check_ref(&segments[0], span),
                len => {
                    let prefix = &segments[len - 2];
                    let last = &segments[len - 1];
                    if len == 2 && prefix == "Self" {
                        return;
                    }
                    if self.check_qualified_item(prefix, last, span) {
                        return;
                    }
                    // Handle associated type paths like `PrivateTrait::Assoc` or `sub::PrivateTrait::Assoc`.
                    if len == 2 {
                        if !self.known_mod_names.contains(prefix) {
                            self.check_ref(prefix, span);
                        }
                    } else {
                        let grandprefix = &segments[len - 3];
                        self.check_qualified_item(grandprefix, prefix, span);
                    }
                }
            }
        }

        /// Checks value/call/pattern paths where either the terminal segment is a qualified item
        /// (`sub::secret_fn`, `sub::SECRET`) or the penultimate segment is a private parent item
        /// (`SecretEffect::op`, `sub::SecretEffect::op`, `SecretEnum::Variant`, `SecretStruct::new`).
        fn check_path_or_parent_ref(&mut self, segments: &[String], span: Span) {
            match segments.len() {
                0 => {}
                1 => self.check_ref(&segments[0], span),
                len => {
                    let prefix = &segments[len - 2];
                    let last = &segments[len - 1];
                    if self.check_qualified_item(prefix, last, span) {
                        return;
                    }
                    if len == 2 {
                        if !self.known_mod_names.contains(prefix) {
                            self.check_ref(prefix, span);
                        }
                    } else {
                        let grandprefix = &segments[len - 3];
                        self.check_qualified_item(grandprefix, prefix, span);
                    }
                }
            }
        }

        fn visit_generic_params(&mut self, generics: &[ichor_ast::GenericParam]) {
            for gp in generics {
                match gp {
                    ichor_ast::GenericParam::Type { bounds, span, .. } => {
                        for bound in bounds {
                            self.check_path_ref(bound, *span);
                        }
                    }
                    ichor_ast::GenericParam::Const { ty, .. } => {
                        self.visit_type(ty);
                    }
                }
            }
        }

        fn bind_const_generics(&mut self, generics: &[ichor_ast::GenericParam]) {
            for gp in generics {
                match gp {
                    ichor_ast::GenericParam::Type { .. } => {}
                    ichor_ast::GenericParam::Const { name, .. } => {
                        self.bind(name.clone());
                    }
                }
            }
        }

        fn visit_type_arg(&mut self, arg: &ichor_ast::TypeArg) {
            match arg {
                ichor_ast::TypeArg::Type(t) => self.visit_type(t),
                ichor_ast::TypeArg::ConstInt(_) => {}
            }
        }

        fn visit_type(&mut self, ty: &ichor_ast::TypeExpr) {
            match &ty.kind {
                ichor_ast::TypeExprKind::Named(n) => self.check_ref(n, ty.span),
                ichor_ast::TypeExprKind::Path(segs) => self.check_path_ref(segs, ty.span),
                ichor_ast::TypeExprKind::Generic { name, args } => {
                    self.check_ref(name, ty.span);
                    for a in args {
                        self.visit_type_arg(a);
                    }
                }
                ichor_ast::TypeExprKind::Ref { inner, .. }
                | ichor_ast::TypeExprKind::RawPtr { inner, .. }
                | ichor_ast::TypeExprKind::Box(inner)
                | ichor_ast::TypeExprKind::Slice(inner)
                | ichor_ast::TypeExprKind::Array { elem: inner, .. }
                | ichor_ast::TypeExprKind::Simd { elem: inner, .. } => {
                    self.visit_type(inner);
                }
                ichor_ast::TypeExprKind::Tuple(elems) => {
                    for e in elems {
                        self.visit_type(e);
                    }
                }
                ichor_ast::TypeExprKind::FnPtr { params, ret, .. } => {
                    for p in params {
                        self.visit_type(p);
                    }
                    if let Some(ret) = ret {
                        self.visit_type(ret);
                    }
                }
                ichor_ast::TypeExprKind::Unit | ichor_ast::TypeExprKind::Error => {}
            }
        }

        fn visit_pattern(&mut self, pat: &ichor_ast::Pattern, bindings: &mut Vec<String>) {
            match &pat.kind {
                ichor_ast::PatternKind::Wildcard
                | ichor_ast::PatternKind::IntLit(_)
                | ichor_ast::PatternKind::FloatLit(_)
                | ichor_ast::PatternKind::CharLit(_)
                | ichor_ast::PatternKind::StringLit(_)
                | ichor_ast::PatternKind::BoolLit(_)
                | ichor_ast::PatternKind::Range { .. } => {}
                ichor_ast::PatternKind::Binding { name, .. } => {
                    bindings.push(name.clone());
                }
                ichor_ast::PatternKind::Or(pats)
                | ichor_ast::PatternKind::Tuple(pats)
                | ichor_ast::PatternKind::Slice(pats) => {
                    for p in pats {
                        self.visit_pattern(p, bindings);
                    }
                }
                ichor_ast::PatternKind::Path(path) => {
                    self.check_path_or_parent_ref(path, pat.span);
                }
                ichor_ast::PatternKind::TupleVariant { path, fields } => {
                    self.check_path_or_parent_ref(path, pat.span);
                    for f in fields {
                        self.visit_pattern(f, bindings);
                    }
                }
                ichor_ast::PatternKind::StructVariant { path, fields, .. } => {
                    self.check_path_or_parent_ref(path, pat.span);
                    for (fname, subpat) in fields {
                        if let Some(sp) = subpat {
                            self.visit_pattern(sp, bindings);
                        } else {
                            bindings.push(fname.clone());
                        }
                    }
                }
            }
        }

        fn visit_block(&mut self, block: &ichor_ast::Block) {
            self.push_scope();
            for stmt in &block.stmts {
                self.visit_stmt(stmt);
            }
            if let Some(tail) = &block.tail_expr {
                self.visit_expr(tail);
            }
            self.pop_scope();
        }

        fn visit_stmt(&mut self, stmt: &ichor_ast::Stmt) {
            match &stmt.kind {
                ichor_ast::StmtKind::Let { name, ty, init, .. } => {
                    if let Some(t) = ty {
                        self.visit_type(t);
                    }
                    self.visit_expr(init);
                    self.bind(name.clone());
                }
                ichor_ast::StmtKind::LetPat { pat, ty, init } => {
                    if let Some(t) = ty {
                        self.visit_type(t);
                    }
                    self.visit_expr(init);
                    let mut bindings = Vec::new();
                    self.visit_pattern(pat, &mut bindings);
                    for b in bindings {
                        self.bind(b);
                    }
                }
                ichor_ast::StmtKind::Assign { target, value } => {
                    self.visit_expr(target);
                    self.visit_expr(value);
                }
                ichor_ast::StmtKind::Expr(e) => {
                    self.visit_expr(e);
                }
                ichor_ast::StmtKind::If {
                    cond,
                    then_block,
                    else_block,
                } => {
                    self.visit_expr(cond);
                    self.visit_block(then_block);
                    if let Some(eb) = else_block {
                        self.visit_block(eb);
                    }
                }
                ichor_ast::StmtKind::While { cond, body } => {
                    self.visit_expr(cond);
                    self.visit_block(body);
                }
                ichor_ast::StmtKind::For { pat, iter, body } => {
                    self.visit_expr(iter);
                    self.push_scope();
                    let mut bindings = Vec::new();
                    self.visit_pattern(pat, &mut bindings);
                    for b in bindings {
                        self.bind(b);
                    }
                    self.visit_block(body);
                    self.pop_scope();
                }
                ichor_ast::StmtKind::Loop { body } | ichor_ast::StmtKind::Scope { body } => {
                    self.visit_block(body);
                }
                ichor_ast::StmtKind::Return(opt_e) | ichor_ast::StmtKind::BreakVal(opt_e) => {
                    if let Some(e) = opt_e {
                        self.visit_expr(e);
                    }
                }
                ichor_ast::StmtKind::Break
                | ichor_ast::StmtKind::Continue
                | ichor_ast::StmtKind::Error => {}
            }
        }

        fn visit_expr(&mut self, expr: &ichor_ast::Expr) {
            match &expr.kind {
                ichor_ast::ExprKind::IntLit(_)
                | ichor_ast::ExprKind::FloatLit(_)
                | ichor_ast::ExprKind::BoolLit(_)
                | ichor_ast::ExprKind::CharLit(_)
                | ichor_ast::ExprKind::StringLit(_)
                | ichor_ast::ExprKind::UnitLit
                | ichor_ast::ExprKind::Error => {}
                ichor_ast::ExprKind::StringInterp { exprs, .. } => {
                    for e in exprs {
                        self.visit_expr(e);
                    }
                }
                ichor_ast::ExprKind::Ident(name) => {
                    if !self.is_bound(name) {
                        self.check_ref(name, expr.span);
                    }
                }
                ichor_ast::ExprKind::PathExpr(path) => {
                    self.check_path_or_parent_ref(path, expr.span);
                }
                ichor_ast::ExprKind::Call {
                    callee,
                    type_args,
                    args,
                } => {
                    if !self.is_bound(callee) {
                        self.check_ref(callee, expr.span);
                    }
                    for t in type_args {
                        self.visit_type(t);
                    }
                    for a in args {
                        self.visit_expr(a);
                    }
                }
                ichor_ast::ExprKind::PathCall {
                    path,
                    type_args,
                    args,
                } => {
                    self.check_path_or_parent_ref(path, expr.span);
                    for ta in type_args {
                        self.visit_type_arg(ta);
                    }
                    for a in args {
                        self.visit_expr(a);
                    }
                }
                ichor_ast::ExprKind::SimdAssociatedCall { ty, args, .. } => {
                    self.visit_type(ty);
                    for a in args {
                        self.visit_expr(a);
                    }
                }
                ichor_ast::ExprKind::StructLit {
                    name,
                    type_args,
                    fields,
                } => {
                    self.check_ref(name, expr.span);
                    for t in type_args {
                        self.visit_type(t);
                    }
                    for (_, v) in fields {
                        self.visit_expr(v);
                    }
                }
                ichor_ast::ExprKind::EnumVariant {
                    enum_name, fields, ..
                } => {
                    if let Some(en) = enum_name {
                        self.check_ref(en, expr.span);
                    }
                    match fields {
                        ichor_ast::EnumVariantInit::Unit => {}
                        ichor_ast::EnumVariantInit::Tuple(es) => {
                            for e in es {
                                self.visit_expr(e);
                            }
                        }
                        ichor_ast::EnumVariantInit::Struct(fs) => {
                            for (_, e) in fs {
                                self.visit_expr(e);
                            }
                        }
                    }
                }
                ichor_ast::ExprKind::Binary { lhs, rhs, .. }
                | ichor_ast::ExprKind::Index {
                    base: lhs,
                    index: rhs,
                }
                | ichor_ast::ExprKind::Range {
                    start: lhs,
                    end: rhs,
                    ..
                } => {
                    self.visit_expr(lhs);
                    self.visit_expr(rhs);
                }
                ichor_ast::ExprKind::Unary { expr: inner, .. }
                | ichor_ast::ExprKind::Borrow { expr: inner, .. }
                | ichor_ast::ExprKind::Move(inner)
                | ichor_ast::ExprKind::MutArg(inner)
                | ichor_ast::ExprKind::Deref(inner)
                | ichor_ast::ExprKind::TryOp(inner)
                | ichor_ast::ExprKind::Await(inner)
                | ichor_ast::ExprKind::FieldAccess { base: inner, .. }
                | ichor_ast::ExprKind::TupleIndex { base: inner, .. }
                | ichor_ast::ExprKind::ArrayRepeat { value: inner, .. } => {
                    self.visit_expr(inner);
                }
                ichor_ast::ExprKind::Cast { expr: inner, ty } => {
                    self.visit_expr(inner);
                    self.visit_type(ty);
                }
                ichor_ast::ExprKind::MethodCall { receiver, args, .. } => {
                    self.visit_expr(receiver);
                    for a in args {
                        self.visit_expr(a);
                    }
                }
                ichor_ast::ExprKind::CallExpr { callee, args } => {
                    self.visit_expr(callee);
                    for a in args {
                        self.visit_expr(a);
                    }
                }
                ichor_ast::ExprKind::Tuple(es) | ichor_ast::ExprKind::ArrayLit(es) => {
                    for e in es {
                        self.visit_expr(e);
                    }
                }
                ichor_ast::ExprKind::Match { scrutinee, arms } => {
                    self.visit_expr(scrutinee);
                    for arm in arms {
                        self.push_scope();
                        let mut bindings = Vec::new();
                        self.visit_pattern(&arm.pat, &mut bindings);
                        for b in bindings {
                            self.bind(b);
                        }
                        if let Some(g) = &arm.guard {
                            self.visit_expr(g);
                        }
                        self.visit_expr(&arm.body);
                        self.pop_scope();
                    }
                }
                ichor_ast::ExprKind::IfExpr {
                    cond,
                    then_block,
                    else_branch,
                } => {
                    self.visit_expr(cond);
                    self.visit_block(then_block);
                    if let Some(eb) = else_branch {
                        self.visit_expr(eb);
                    }
                }
                ichor_ast::ExprKind::LoopExpr(b)
                | ichor_ast::ExprKind::BlockExpr(b)
                | ichor_ast::ExprKind::UnsafeBlock(b) => {
                    self.visit_block(b);
                }
                ichor_ast::ExprKind::TryCatch {
                    try_block,
                    catch_pat,
                    catch_block,
                } => {
                    self.visit_block(try_block);
                    self.push_scope();
                    let mut bindings = Vec::new();
                    self.visit_pattern(catch_pat, &mut bindings);
                    for b in bindings {
                        self.bind(b);
                    }
                    self.visit_block(catch_block);
                    self.pop_scope();
                }
                ichor_ast::ExprKind::Provide { bindings, body } => {
                    for (eff_path, binding_expr) in bindings {
                        self.check_path_ref(eff_path, binding_expr.span);
                        self.visit_expr(binding_expr);
                    }
                    self.visit_block(body);
                }
                ichor_ast::ExprKind::Closure { params, body } => {
                    for (_, opt_ty) in params {
                        if let Some(ty) = opt_ty {
                            self.visit_type(ty);
                        }
                    }
                    self.push_scope();
                    for (pname, _) in params {
                        self.bind(pname.clone());
                    }
                    self.visit_expr(body);
                    self.pop_scope();
                }
            }
        }

        fn visit_fn_sig(&mut self, sig: &ichor_ast::FnSigDef) {
            self.visit_generic_params(&sig.generics);
            for p in &sig.params {
                self.visit_type(&p.ty);
            }
            if let Some(rt) = &sig.return_type {
                self.visit_type(rt);
            }
            for fail_ty in &sig.fails {
                self.visit_type(fail_ty);
            }
            for eff_path in &sig.needs {
                self.check_path_ref(eff_path, sig.span);
            }
            for (_, bounds) in &sig.where_bounds {
                for bound in bounds {
                    self.check_path_ref(bound, sig.span);
                }
            }
        }

        fn visit_fn_def(&mut self, f: &ichor_ast::FnDef) {
            self.visit_generic_params(&f.generics);
            for p in &f.params {
                self.visit_type(&p.ty);
            }
            if let Some(rt) = &f.return_type {
                self.visit_type(rt);
            }
            for fail_ty in &f.fails {
                self.visit_type(fail_ty);
            }
            for eff_path in &f.needs {
                self.check_path_ref(eff_path, f.span);
            }
            for (_, bounds) in &f.where_bounds {
                for bound in bounds {
                    self.check_path_ref(bound, f.span);
                }
            }
            self.push_scope();
            self.bind_const_generics(&f.generics);
            for p in &f.params {
                self.bind(p.name.clone());
            }
            self.visit_block(&f.body);
            self.pop_scope();
        }

        fn visit_item(&mut self, item: &Item) {
            match item {
                Item::Function(f) => {
                    self.visit_fn_def(f);
                }
                Item::ExternFn(ef) => {
                    for p in &ef.params {
                        self.visit_type(&p.ty);
                    }
                    if let Some(rt) = &ef.return_type {
                        self.visit_type(rt);
                    }
                }
                Item::Static(st) => {
                    self.visit_type(&st.ty);
                    self.visit_expr(&st.init);
                }
                Item::Const(c) => {
                    self.visit_type(&c.ty);
                    self.visit_expr(&c.init);
                }
                Item::Struct(s) => {
                    self.visit_generic_params(&s.generics);
                    match &s.kind {
                        ichor_ast::StructKind::Named | ichor_ast::StructKind::Unit => {}
                        ichor_ast::StructKind::Tuple(tys) => {
                            for t in tys {
                                self.visit_type(t);
                            }
                        }
                    }
                    for field in &s.fields {
                        self.visit_type(&field.ty);
                    }
                }
                Item::Enum(e) => {
                    self.visit_generic_params(&e.generics);
                    for v in &e.variants {
                        match &v.kind {
                            ichor_ast::VariantKind::Unit => {}
                            ichor_ast::VariantKind::Tuple(tys) => {
                                for t in tys {
                                    self.visit_type(t);
                                }
                            }
                            ichor_ast::VariantKind::Struct(fields) => {
                                for field in fields {
                                    self.visit_type(&field.ty);
                                }
                            }
                        }
                    }
                }
                Item::Trait(tr) => {
                    self.visit_generic_params(&tr.generics);
                    for supertrait in &tr.supertraits {
                        self.check_path_ref(supertrait, tr.span);
                    }
                    for m in &tr.methods {
                        self.visit_fn_sig(&m.sig);
                        if let Some(body) = &m.default_body {
                            self.push_scope();
                            self.bind_const_generics(&m.sig.generics);
                            for p in &m.sig.params {
                                self.bind(p.name.clone());
                            }
                            self.visit_block(body);
                            self.pop_scope();
                        }
                    }
                }
                Item::Impl(imp) => {
                    self.visit_generic_params(&imp.generics);
                    if let Some(tr) = &imp.trait_ref {
                        self.visit_type(tr);
                    }
                    self.visit_type(&imp.target_type);
                    for ta in &imp.assoc_types {
                        self.visit_generic_params(&ta.generics);
                        self.visit_type(&ta.ty);
                    }
                    for c in &imp.consts {
                        self.visit_type(&c.ty);
                        self.visit_expr(&c.init);
                    }
                    for m in &imp.methods {
                        self.visit_fn_def(m);
                    }
                }
                Item::TraitImpl(ti) => {
                    self.check_ref(&ti.target_type, ti.span);
                }
                Item::Effect(eff) => {
                    self.visit_generic_params(&eff.generics);
                    for op in &eff.operations {
                        self.visit_fn_sig(op);
                    }
                }
                Item::TypeAlias(ta) => {
                    self.visit_generic_params(&ta.generics);
                    self.visit_type(&ta.ty);
                }
                Item::Mod(m) => {
                    if let Some(inline_items) = &m.items {
                        for inline_item in inline_items {
                            self.visit_item(inline_item);
                        }
                    }
                }
                Item::Import(_) => {}
            }
        }
    }

    let mut errors = Vec::new();
    for (item, origin) in ast.items.iter().zip(origins.iter()) {
        if origin.is_std {
            continue;
        }
        let mut checker = VisibilityChecker {
            caller_file: &origin.file_path,
            private_items: &private_items,
            known_mod_names: &known_mod_names,
            defined_in_file: &defined_in_file,
            scopes: Vec::new(),
            errors: &mut errors,
        };
        checker.visit_item(item);
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Returns `true` strictly when `file_path` canonicalizes inside `trusted_std_root`.
fn is_trusted_std_file(file_path: &Path, trusted_std_root: Option<&Path>) -> bool {
    let Some(root) = trusted_std_root else {
        return false;
    };
    std::fs::canonicalize(file_path)
        .map(|canon| canon.starts_with(root))
        .unwrap_or(false)
}

/// Resolves a module path like `["std", "alloc", "allocator"]` or `["dep_pkg", "sub"]`
/// to a `.ichor` file path.
pub(crate) fn resolve_import_path(
    current_file: &Path,
    module_path: &[String],
    span: Span,
    graph: Option<&PackageGraph>,
) -> Result<PathBuf, Diagnostic> {
    if module_path.is_empty() {
        return Err(Diagnostic::error(
            "E0120",
            "empty import path",
            span,
        )
        .with_file(current_file.display().to_string()));
    }

    // Strict canonical provenance for `std::` imports:
    // Resolve ONLY against the canonical trusted stdlib root (ICHOR_STD_PATH, executable-relative
    // toolchain directory, or compile-time `std/` root), NEVER against local parent directories,
    // `current_dir`, or third-party dependencies.
    if module_path.first().map(|s| s.as_str()) == Some("std") {
        let tail = &module_path[1..];
        let mut stripped = PathBuf::new();
        let mut valid_segments = !tail.is_empty();
        for seg in tail {
            if seg.is_empty()
                || seg == "."
                || seg == ".."
                || seg.contains('/')
                || seg.contains('\\')
            {
                valid_segments = false;
                break;
            }
            stripped.push(seg);
        }
        let mut stripped_mod = stripped.clone();
        stripped_mod.push("mod");
        stripped_mod.set_extension(SOURCE_EXTENSION);
        stripped.set_extension(SOURCE_EXTENSION);

        if valid_segments {
            if let Some(trusted_std_root) = locate_trusted_std_dir() {
                for candidate in [
                    trusted_std_root.join(&stripped),
                    trusted_std_root.join(&stripped_mod),
                ] {
                    if candidate.is_file() {
                        if let Ok(canon) = std::fs::canonicalize(&candidate) {
                            if canon.starts_with(&trusted_std_root) {
                                return Ok(canon);
                            }
                        }
                    }
                }
            }
        }

        return Err(Diagnostic::error(
            "E0121",
            format!(
                "cannot resolve standard library module `{}` in trusted `std/` root",
                module_path.join("::"),
            ),
            span,
        )
        .with_file(current_file.display().to_string()));
    }

    // 0. Check declared package dependencies in the active PackageGraph
    if let Some(g) = graph {
        if let Some(dep_file) = g.resolve_dependency_import(current_file, module_path) {
            return Ok(dep_file);
        }
    }

    let mut rel = PathBuf::new();
    for seg in module_path {
        rel.push(seg);
    }
    let mut rel_mod = rel.clone();
    rel_mod.push("mod");
    rel_mod.set_extension(SOURCE_EXTENSION);
    rel.set_extension(SOURCE_EXTENSION);

    // 1. Check relative to current file's directory and every ancestor directory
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

    // 2. Check relative to ICHOR_STD_PATH if configured
    if let Ok(std_root) = std::env::var("ICHOR_STD_PATH") {
        let candidate = PathBuf::from(&std_root).join(&rel);
        if candidate.is_file() {
            return Ok(candidate);
        }
        let candidate_mod = PathBuf::from(&std_root).join(&rel_mod);
        if candidate_mod.is_file() {
            return Ok(candidate_mod);
        }
        // Also allow ICHOR_STD_PATH to point directly at the `std` directory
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

    // 3. Check relative to current working directory and its ancestors (for `std::*` etc.)
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir_opt: Option<&Path> = Some(&cwd);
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
    }

    // 4. Check relative to the compiler executable's ancestors (so `ichor` works from `/tmp` etc.)
    if let Ok(exe) = std::env::current_exe() {
        let mut dir_opt = exe.parent();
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

/// Recursively loads, lexes, parses, and merges a `.ichor` file and all its transitive `import`s,
/// tracking per-item source file origin for capability checking.
///
/// When `include_tests` is `false`, `#[test]` functions and test-only imports (`#[cfg(test)]` /
/// `#[test]`) are stripped before returning so standard builds carry zero test overhead.
/// Loaded program, per-item source origins, and per-module content fingerprints.
pub(crate) type LoadedProgram = (Program, Vec<ItemOrigin>, Vec<(String, Fingerprint)>);

pub(crate) fn load_program_with_imports(
    entry_path: &Path,
    graph: Option<&PackageGraph>,
    include_tests: bool,
    timings: &mut PhaseTimings,
) -> Result<LoadedProgram, Vec<Diagnostic>> {
    let trusted_std_root = locate_trusted_std_dir();

    struct ParsedModule {
        file_str: String,
        is_std: bool,
        source_fp: Fingerprint,
        own_items: Vec<Item>,
        // (dep_canonical_path, loaded_via_mod, mod_name)
        deps: Vec<(PathBuf, bool, Option<String>)>,
    }

    fn parse_single_file(
        file_path: &Path,
        mod_id: ichor_ast::ModuleId,
    ) -> Result<(Fingerprint, Program, u128, u128), Vec<Diagnostic>> {
        let file_str = file_path.display().to_string();
        let source = load_source_file(file_path).map_err(|e| {
            vec![Diagnostic::error("E0123", e, Span::dummy()).with_file(&file_str)]
        })?;
        let source_fp = fingerprint_bytes(source.as_bytes());

        let t_lex = Instant::now();
        let tokens = ichor_lexer::lex(&source).map_err(|diags| {
            diags
                .into_iter()
                .map(|d| d.with_file(&file_str))
                .collect::<Vec<_>>()
        })?;
        let lex_us = t_lex.elapsed().as_micros();

        let t_parse = Instant::now();
        let prog = ichor_parser::parse_with_module_id(&tokens, mod_id).map_err(|diags| {
            diags
                .into_iter()
                .map(|d| d.with_file(&file_str))
                .collect::<Vec<_>>()
        })?;
        let parse_us = t_parse.elapsed().as_micros();

        Ok((source_fp, prog, lex_us, parse_us))
    }

    let entry_canonical =
        std::fs::canonicalize(entry_path).unwrap_or_else(|_| entry_path.to_path_buf());
    let mut seen_canon: HashSet<PathBuf> = HashSet::new();
    seen_canon.insert(entry_canonical.clone());
    let mut frontier: Vec<(PathBuf, PathBuf)> =
        vec![(entry_path.to_path_buf(), entry_canonical.clone())];
    let mut parsed_modules: HashMap<PathBuf, ParsedModule> = HashMap::new();
    let mut next_module_id: u32 = 0;

    // Phase 1: Wave-based parallel file read, lex, and parse.
    while !frontier.is_empty() {
        let wave_with_ids: Vec<(PathBuf, PathBuf, ichor_ast::ModuleId)> = frontier
            .into_iter()
            .map(|(fp, canon)| {
                let mid = ichor_ast::ModuleId(next_module_id);
                next_module_id = next_module_id.wrapping_add(1);
                (fp, canon, mid)
            })
            .collect();

        let wave_results = if wave_with_ids.len() > 1 {
            let num_threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
                .min(wave_with_ids.len());
            if num_threads <= 1 {
                wave_with_ids
                    .into_iter()
                    .map(|(fp, canon, mid)| {
                        let r = parse_single_file(&fp, mid);
                        (fp, canon, r)
                    })
                    .collect::<Vec<_>>()
            } else {
                let wave_start = Instant::now();
                let chunk_size = wave_with_ids.len().div_ceil(num_threads);
                let chunks_out = std::thread::scope(|s| {
                    let mut handles = Vec::new();
                    for chunk in wave_with_ids.chunks(chunk_size) {
                        handles.push(s.spawn(move || {
                            let mut out = Vec::with_capacity(chunk.len());
                            for (fp, canon, mid) in chunk {
                                let r = parse_single_file(fp, *mid);
                                out.push((fp.clone(), canon.clone(), r));
                            }
                            out
                        }));
                    }
                    handles
                        .into_iter()
                        .flat_map(|h| h.join().expect("module parse thread panicked"))
                        .collect::<Vec<_>>()
                });
                let wall_us = wave_start.elapsed().as_micros();
                let (sum_lex, sum_parse) = chunks_out.iter().fold((0u128, 0u128), |(l, p), (_, _, r)| {
                    if let Ok((_, _, lu, pu)) = r {
                        (l + *lu, p + *pu)
                    } else {
                        (l, p)
                    }
                });
                let sum_total = sum_lex + sum_parse;
                timings.lex_us += (wall_us * sum_lex).checked_div(sum_total).unwrap_or(0);
                timings.parse_us += (wall_us * sum_parse).checked_div(sum_total).unwrap_or(0);
                // Zero out per-item timings since we already attributed wall time above.
                chunks_out
                    .into_iter()
                    .map(|(fp, canon, r)| (fp, canon, r.map(|(sfp, prog, _, _)| (sfp, prog, 0, 0))))
                    .collect::<Vec<_>>()
            }
        } else {
            wave_with_ids
                .into_iter()
                .map(|(fp, canon, mid)| {
                    let r = parse_single_file(&fp, mid);
                    (fp, canon, r)
                })
                .collect()
        };

        let mut next_frontier: Vec<(PathBuf, PathBuf)> = Vec::new();
        for (file_path, canonical, res) in wave_results {
            let (source_fp, prog, lex_us, parse_us) = res?;
            timings.lex_us += lex_us;
            timings.parse_us += parse_us;

            let is_std = is_trusted_std_file(&file_path, trusted_std_root.as_deref());
            let file_str = file_path.display().to_string();
            let mut own_items = Vec::new();
            let mut deps = Vec::new();

            for item in prog.items {
                match item {
                    Item::Import(imp) => {
                        if !include_tests && imp.is_test_only() {
                            continue;
                        }
                        let target =
                            resolve_import_path_flexible(&file_path, &imp.path, imp.span, graph)
                                .map_err(|d| vec![d])?;
                        let target_canon =
                            std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
                        deps.push((target_canon.clone(), false, None));
                        if seen_canon.insert(target_canon.clone()) {
                            next_frontier.push((target, target_canon));
                        }
                    }
                    Item::Mod(m) => {
                        if let Some(inline_items) = m.items {
                            own_items.extend(inline_items);
                        } else {
                            let target = resolve_mod_path(&file_path, &m.name, m.span)
                                .map_err(|d| vec![d])?;
                            let target_canon =
                                std::fs::canonicalize(&target).unwrap_or_else(|_| target.clone());
                            deps.push((target_canon.clone(), true, Some(m.name.clone())));
                            if seen_canon.insert(target_canon.clone()) {
                                next_frontier.push((target, target_canon));
                            }
                        }
                    }
                    Item::Function(f) => {
                        if !include_tests && f.is_test_only() {
                            continue;
                        }
                        own_items.push(Item::Function(f));
                    }
                    other => own_items.push(other),
                }
            }

            parsed_modules.insert(
                canonical,
                ParsedModule {
                    file_str,
                    is_std,
                    source_fp,
                    own_items,
                    deps,
                },
            );
        }
        frontier = next_frontier;
    }

    // Phase 2: Deterministic DFS post-order merge and circular-import detection.
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut active_stack: HashSet<PathBuf> = HashSet::new();
    let mut merged_items: Vec<Item> = Vec::new();
    let mut merged_origins: Vec<ItemOrigin> = Vec::new();
    let mut module_fingerprints: Vec<(String, Fingerprint)> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn merge_dfs(
        canonical: &Path,
        loaded_via_mod: bool,
        mod_name: Option<String>,
        parsed_modules: &mut HashMap<PathBuf, ParsedModule>,
        visited: &mut HashSet<PathBuf>,
        active_stack: &mut HashSet<PathBuf>,
        merged_items: &mut Vec<Item>,
        merged_origins: &mut Vec<ItemOrigin>,
        module_fingerprints: &mut Vec<(String, Fingerprint)>,
    ) -> Result<(), Vec<Diagnostic>> {
        if visited.contains(canonical) {
            return Ok(());
        }
        let file_str = parsed_modules
            .get(canonical)
            .map(|m| m.file_str.clone())
            .unwrap_or_else(|| canonical.display().to_string());
        if active_stack.contains(canonical) {
            return Err(vec![Diagnostic::error(
                "E0122",
                format!("circular module import involving `{}`", file_str),
                Span::dummy(),
            )
            .with_file(&file_str)]);
        }
        active_stack.insert(canonical.to_path_buf());

        let deps = parsed_modules
            .get(canonical)
            .map(|m| m.deps.clone())
            .unwrap_or_default();
        for (dep_canon, dep_via_mod, dep_mod_name) in deps {
            merge_dfs(
                &dep_canon,
                dep_via_mod,
                dep_mod_name,
                parsed_modules,
                visited,
                active_stack,
                merged_items,
                merged_origins,
                module_fingerprints,
            )?;
        }

        if let Some(pm) = parsed_modules.remove(canonical) {
            for item in pm.own_items {
                merged_items.push(item);
                merged_origins.push(ItemOrigin {
                    file_path: pm.file_str.clone(),
                    is_std: pm.is_std,
                    loaded_via_mod,
                    mod_name: mod_name.clone(),
                });
            }
            module_fingerprints.push((canonical.display().to_string(), pm.source_fp));
        }

        active_stack.remove(canonical);
        visited.insert(canonical.to_path_buf());
        Ok(())
    }

    merge_dfs(
        &entry_canonical,
        false,
        None,
        &mut parsed_modules,
        &mut visited,
        &mut active_stack,
        &mut merged_items,
        &mut merged_origins,
        &mut module_fingerprints,
    )?;

    let mut program = Program { items: merged_items };
    inject_builtin_prelude(&mut program, Some(&mut merged_origins));
    check_module_visibility(&program, &merged_origins)?;

    Ok((program, merged_origins, module_fingerprints))
}

/// Verifies manifest-level and AST-level capabilities for all loaded items against the
/// resolved `PackageGraph`.
pub(crate) fn check_program_capabilities(
    ast: &Program,
    origins: &[ItemOrigin],
    graph: &PackageGraph,
) -> Result<(), Vec<Diagnostic>> {
    let mut diags = ichor_manifest::check_manifest_capability_grants(graph);

    let mut extern_fn_names: HashSet<String> = HashSet::new();
    for item in &ast.items {
        if let Item::ExternFn(ef) = item {
            extern_fn_names.insert(ef.name.clone());
        }
    }

    let std_fn_caps = ichor_manifest::build_std_capability_summary(
        ast.items
            .iter()
            .zip(origins.iter())
            .map(|(item, origin)| (item, origin.is_std)),
    );

    for (item, origin) in ast.items.iter().zip(origins.iter()) {
        if origin.is_std {
            continue;
        }
        if let Some(pkg) = graph.owner_of_file(Path::new(&origin.file_path)) {
            ichor_manifest::check_item_capabilities_with_summary(
                item,
                pkg,
                &origin.file_path,
                &extern_fn_names,
                &std_fn_caps,
                &mut diags,
            );
        } else {
            // Fail closed: any non-std file with no registered owner in PackageGraph
            // is checked under default-deny restrictions (`CapabilitySet::deny_all()`).
            let unowned = ResolvedPackage::unowned_default_deny(Path::new(&origin.file_path));
            ichor_manifest::check_item_capabilities_with_summary(
                item,
                &unowned,
                &origin.file_path,
                &extern_fn_names,
                &std_fn_caps,
                &mut diags,
            );
        }
    }

    if diags.is_empty() {
        Ok(())
    } else {
        Err(diags)
    }
}

/// Recursively loads, lexes, parses, and merges a `.ichor` file and all its transitive `import`s
/// with full error recovery so multiple independent syntax and import errors are collected.
fn load_program_with_imports_lossy(
    entry_path: &Path,
    graph: Option<&PackageGraph>,
    timings: &mut PhaseTimings,
) -> (Program, Vec<ItemOrigin>, String, Vec<Diagnostic>) {
    let trusted_std_root = locate_trusted_std_dir();
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut active_stack: HashSet<PathBuf> = HashSet::new();
    let mut merged_items: Vec<Item> = Vec::new();
    let mut merged_origins: Vec<ItemOrigin> = Vec::new();
    let mut next_module_id: u32 = 0;
    let mut combined_source = String::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn visit(
        file_path: &Path,
        trusted_std_root: Option<&Path>,
        loaded_via_mod: bool,
        mod_name: Option<String>,
        graph: Option<&PackageGraph>,
        visited: &mut HashSet<PathBuf>,
        active_stack: &mut HashSet<PathBuf>,
        merged_items: &mut Vec<Item>,
        merged_origins: &mut Vec<ItemOrigin>,
        next_module_id: &mut u32,
        combined_source: &mut String,
        diagnostics: &mut Vec<Diagnostic>,
        timings: &mut PhaseTimings,
    ) {
        let file_str = file_path.display().to_string();
        let canonical =
            std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        if visited.contains(&canonical) {
            return;
        }
        let is_std = is_trusted_std_file(file_path, trusted_std_root);
        if active_stack.contains(&canonical) {
            diagnostics.push(
                Diagnostic::error(
                    "E0122",
                    format!("circular module import involving `{}`", file_path.display()),
                    Span::dummy(),
                )
                .with_file(file_str),
            );
            return;
        }
        active_stack.insert(canonical.clone());

        let source = match load_source_file(file_path) {
            Ok(s) => s,
            Err(e) => {
                diagnostics.push(
                    Diagnostic::error("E0123", e, Span::dummy()).with_file(file_str),
                );
                active_stack.remove(&canonical);
                return;
            }
        };
        combined_source.push_str(&source);
        combined_source.push('\n');

        let t = Instant::now();
        let (tokens, lex_errs) = ichor_lexer::lex_lossy(&source);
        timings.lex_us += t.elapsed().as_micros();
        for d in lex_errs {
            diagnostics.push(d.with_file(file_str.clone()));
        }

        let t = Instant::now();
        let mod_id = ichor_ast::ModuleId(*next_module_id);
        *next_module_id = next_module_id.wrapping_add(1);
        let (prog, parse_errs) = ichor_parser::parse_lossy_with_module_id(&tokens, mod_id);
        timings.parse_us += t.elapsed().as_micros();
        for d in parse_errs {
            diagnostics.push(d.with_file(file_str.clone()));
        }

        let mut own_items = Vec::new();
        for item in prog.items {
            match item {
                Item::Import(imp) => {
                    match resolve_import_path_flexible(file_path, &imp.path, imp.span, graph) {
                        Ok(target) => visit(
                            &target,
                            trusted_std_root,
                            false,
                            None,
                            graph,
                            visited,
                            active_stack,
                            merged_items,
                            merged_origins,
                            next_module_id,
                            combined_source,
                            diagnostics,
                            timings,
                        ),
                        Err(d) => diagnostics.push(d.with_file(file_str.clone())),
                    }
                }
                Item::Mod(m) => {
                    if let Some(inline_items) = m.items {
                        own_items.extend(inline_items);
                    } else {
                        match resolve_mod_path(file_path, &m.name, m.span) {
                            Ok(target) => visit(
                                &target,
                                trusted_std_root,
                                true,
                                Some(m.name.clone()),
                                graph,
                                visited,
                                active_stack,
                                merged_items,
                                merged_origins,
                                next_module_id,
                                combined_source,
                                diagnostics,
                                timings,
                            ),
                            Err(d) => diagnostics.push(d.with_file(file_str.clone())),
                        }
                    }
                }
                other => own_items.push(other),
            }
        }

        for item in own_items {
            merged_items.push(item);
            merged_origins.push(ItemOrigin {
                file_path: file_str.clone(),
                is_std,
                loaded_via_mod,
                mod_name: mod_name.clone(),
            });
        }
        active_stack.remove(&canonical);
        visited.insert(canonical);
    }

    visit(
        entry_path,
        trusted_std_root.as_deref(),
        false,
        None,
        graph,
        &mut visited,
        &mut active_stack,
        &mut merged_items,
        &mut merged_origins,
        &mut next_module_id,
        &mut combined_source,
        &mut diagnostics,
        timings,
    );

    let mut program = Program { items: merged_items };
    inject_builtin_prelude(&mut program, Some(&mut merged_origins));
    if let Err(vis_errs) = check_module_visibility(&program, &merged_origins) {
        diagnostics.extend(vis_errs);
    }

    (program, merged_origins, combined_source, diagnostics)
}

/// Explicit target selection flags for package/workspace `build`, `check`, and `run`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetSelection {
    /// Select a specific package in a workspace (or validate against the single root package).
    pub package: Option<String>,
    /// Select a specific binary target by name (`--bin <name>`).
    pub bin: Option<String>,
    /// Select a specific example target by name (`--example <name>`).
    pub example: Option<String>,
}

impl TargetSelection {
    pub fn is_empty(&self) -> bool {
        self.package.is_none() && self.bin.is_none() && self.example.is_none()
    }
}

/// Verifies `ichor.lock` against `graph` whenever `resolve_opts.locked` is enabled.
fn verify_lockfile_if_locked(
    graph: &PackageGraph,
    resolve_opts: &ResolveOptions,
) -> Result<PathBuf, Vec<Diagnostic>> {
    let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
    if resolve_opts.locked {
        let lock_src = std::fs::read_to_string(&lock_path).map_err(|_| {
            vec![Diagnostic::error(
                "E0504",
                format!("`--locked` requires `{}` to exist", lock_path.display()),
                Span::dummy(),
            )
            .with_file(lock_path.display().to_string())
            .with_note("run `ichor pkg lock` to generate `ichor.lock`", None)]
        })?;
        let lock = Lockfile::parse(&lock_src, &lock_path).map_err(|d| vec![d])?;
        lock.verify(graph, &lock_path)?;
    }
    Ok(lock_path)
}

/// Resolves the set of packages targeted by `selection` in `graph`.
fn select_target_packages<'a>(
    graph: &'a PackageGraph,
    selection: &TargetSelection,
    file_str: &str,
) -> Result<Vec<&'a ResolvedPackage>, Vec<Diagnostic>> {
    if selection.bin.is_some() && selection.example.is_some() {
        return Err(vec![Diagnostic::error(
            "E0504",
            "cannot specify both `--bin` and `--example`",
            Span::dummy(),
        )
        .with_file(file_str)]);
    }

    if let Some(ref pkg_name) = selection.package {
        if graph.is_workspace {
            let mut matched = Vec::new();
            let mut available = Vec::new();
            for member_id in &graph.workspace_members {
                if let Some(pkg) = graph.packages.get(member_id) {
                    available.push(pkg.name.clone());
                    if pkg.name == *pkg_name || pkg.id == *pkg_name {
                        matched.push(pkg);
                    }
                }
            }
            if matched.is_empty() {
                return Err(vec![Diagnostic::error(
                    "E0504",
                    format!(
                        "package `{}` not found in workspace (available members: {})",
                        pkg_name,
                        available.join(", ")
                    ),
                    Span::dummy(),
                )
                .with_file(file_str)]);
            }
            return Ok(matched);
        }

        let root = graph.root_package().ok_or_else(|| {
            vec![Diagnostic::error(
                "E0504",
                "manifest has neither `[package]` nor `[workspace]` members",
                Span::dummy(),
            )
            .with_file(file_str)]
        })?;
        if root.name != *pkg_name && root.id != *pkg_name {
            return Err(vec![Diagnostic::error(
                "E0504",
                format!(
                    "package `{}` not found; root package is `{}`",
                    pkg_name, root.name
                ),
                Span::dummy(),
            )
            .with_file(file_str)]);
        }
        return Ok(vec![root]);
    }

    if graph.is_workspace {
        let pkgs: Vec<&ResolvedPackage> = graph
            .workspace_members
            .iter()
            .filter_map(|id| graph.packages.get(id))
            .collect();
        if pkgs.is_empty() {
            return Err(vec![Diagnostic::error(
                "E0504",
                "workspace has no member packages",
                Span::dummy(),
            )
            .with_file(file_str)]);
        }
        Ok(pkgs)
    } else {
        let root = graph.root_package().ok_or_else(|| {
            vec![Diagnostic::error(
                "E0504",
                "manifest has neither `[package]` nor `[workspace]` members",
                Span::dummy(),
            )
            .with_file(file_str)]
        })?;
        Ok(vec![root])
    }
}

/// Finds a single named binary target across `packages`, returning a clear diagnostic if missing or ambiguous.
fn find_selected_bin<'a>(
    packages: &[&'a ResolvedPackage],
    bin_name: &str,
    file_str: &str,
) -> Result<(&'a ResolvedPackage, &'a TargetSpec), Vec<Diagnostic>> {
    let mut matches: Vec<(&ResolvedPackage, &TargetSpec)> = Vec::new();
    let mut available: Vec<String> = Vec::new();
    for pkg in packages {
        for bin in &pkg.bin_targets {
            available.push(format!("{} ({})", bin.name, pkg.name));
            if bin.name == bin_name {
                matches.push((*pkg, bin));
            }
        }
    }
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(vec![Diagnostic::error(
            "E0504",
            if available.is_empty() {
                format!("binary target `{}` not found (no binary targets declared or discovered)", bin_name)
            } else {
                format!(
                    "binary target `{}` not found (available: {})",
                    bin_name,
                    available.join(", ")
                )
            },
            Span::dummy(),
        )
        .with_file(file_str)]),
        _ => {
            let pkgs: Vec<String> = matches.iter().map(|(p, _)| p.name.clone()).collect();
            Err(vec![Diagnostic::error(
                "E0504",
                format!(
                    "binary target `{}` is ambiguous across packages ({}); disambiguate with `-p <package>`",
                    bin_name,
                    pkgs.join(", ")
                ),
                Span::dummy(),
            )
            .with_file(file_str)])
        }
    }
}

/// Finds a single named example target across `packages`, returning a clear diagnostic if missing or ambiguous.
fn find_selected_example<'a>(
    packages: &[&'a ResolvedPackage],
    example_name: &str,
    file_str: &str,
) -> Result<(&'a ResolvedPackage, &'a TargetSpec), Vec<Diagnostic>> {
    let mut matches: Vec<(&ResolvedPackage, &TargetSpec)> = Vec::new();
    let mut available: Vec<String> = Vec::new();
    for pkg in packages {
        for ex in &pkg.example_targets {
            available.push(format!("{} ({})", ex.name, pkg.name));
            if ex.name == example_name {
                matches.push((*pkg, ex));
            }
        }
    }
    match matches.len() {
        1 => Ok(matches[0]),
        0 => Err(vec![Diagnostic::error(
            "E0504",
            if available.is_empty() {
                format!(
                    "example target `{}` not found (no example targets declared or discovered)",
                    example_name
                )
            } else {
                format!(
                    "example target `{}` not found (available: {})",
                    example_name,
                    available.join(", ")
                )
            },
            Span::dummy(),
        )
        .with_file(file_str)]),
        _ => {
            let pkgs: Vec<String> = matches.iter().map(|(p, _)| p.name.clone()).collect();
            Err(vec![Diagnostic::error(
                "E0504",
                format!(
                    "example target `{}` is ambiguous across packages ({}); disambiguate with `-p <package>`",
                    example_name,
                    pkgs.join(", ")
                ),
                Span::dummy(),
            )
            .with_file(file_str)])
        }
    }
}

/// Runs static checking on a package or workspace rooted at `manifest_path` (`ichor.toml`).
pub fn check_package(manifest_path: &Path) -> Result<PhaseTimings, Vec<Diagnostic>> {
    check_package_with_options(manifest_path, &ResolveOptions::default())
}

/// Runs static checking on a package or workspace with explicit `ResolveOptions` (`--offline`, `--locked`).
pub fn check_package_with_options(
    manifest_path: &Path,
    resolve_opts: &ResolveOptions,
) -> Result<PhaseTimings, Vec<Diagnostic>> {
    check_package_with_selection(manifest_path, resolve_opts, &TargetSelection::default())
}

/// Runs static checking on selected package(s)/target(s) with explicit `ResolveOptions` and `TargetSelection`.
pub fn check_package_with_selection(
    manifest_path: &Path,
    resolve_opts: &ResolveOptions,
    selection: &TargetSelection,
) -> Result<PhaseTimings, Vec<Diagnostic>> {
    let graph = PackageGraph::resolve_with_options(manifest_path, resolve_opts)
        .map_err(|d| vec![d])?;
    verify_lockfile_if_locked(&graph, resolve_opts)?;
    let file_str = manifest_path.display().to_string();
    let packages = select_target_packages(&graph, selection, &file_str)?;

    if let Some(ref bin_name) = selection.bin {
        let (_pkg, target) = find_selected_bin(&packages, bin_name, &file_str)?;
        return check_file_with_graph_and_options(&target.path, Some(&graph), &CheckOptions::default());
    }
    if let Some(ref ex_name) = selection.example {
        let (_pkg, target) = find_selected_example(&packages, ex_name, &file_str)?;
        return check_file_with_graph_and_options(&target.path, Some(&graph), &CheckOptions::default());
    }

    let mut total = PhaseTimings::default();
    let mut all_diags = Vec::new();
    for pkg in &packages {
        let mut files_to_check: Vec<PathBuf> = Vec::new();
        if let Some(ref lib) = pkg.lib_target {
            if lib.is_file() {
                files_to_check.push(lib.clone());
            }
        }
        for bin in &pkg.bin_targets {
            if bin.path.is_file() && !files_to_check.contains(&bin.path) {
                files_to_check.push(bin.path.clone());
            }
        }
        if files_to_check.is_empty() && pkg.entry_file.is_file() {
            files_to_check.push(pkg.entry_file.clone());
        }
        for file in files_to_check {
            match check_file_with_graph_and_options(&file, Some(&graph), &CheckOptions::default()) {
                Ok(t) => total.total_us += t.total_us,
                Err(d) => all_diags.extend(d),
            }
        }
    }
    if all_diags.is_empty() {
        Ok(total)
    } else {
        Err(all_diags)
    }
}

/// Summary of building or testing a workspace or package.
#[derive(Debug, Clone)]
pub struct WorkspaceActionReport {
    pub members_processed: Vec<String>,
    pub lockfile_path: PathBuf,
    pub outputs: Vec<(String, Option<PathBuf>)>,
}

/// Builds a single package or all members of a workspace, sharing one root `ichor.lock`.
pub fn build_workspace(
    manifest_path: &Path,
    options: &CompileOptions,
    resolve_opts: &ResolveOptions,
) -> Result<WorkspaceActionReport, Vec<Diagnostic>> {
    build_workspace_with_selection(manifest_path, options, resolve_opts, &TargetSelection::default())
}

/// Builds selected package(s)/target(s) in a single package or workspace, sharing one root `ichor.lock`.
pub fn build_workspace_with_selection(
    manifest_path: &Path,
    options: &CompileOptions,
    resolve_opts: &ResolveOptions,
    selection: &TargetSelection,
) -> Result<WorkspaceActionReport, Vec<Diagnostic>> {
    let graph = PackageGraph::resolve_with_options(manifest_path, resolve_opts)
        .map_err(|d| vec![d])?;
    let lock_path = verify_lockfile_if_locked(&graph, resolve_opts)?;
    if !resolve_opts.locked {
        let lock = Lockfile::from_graph(&graph);
        let _ = std::fs::write(&lock_path, lock.to_toml_string());
    }

    let file_str = manifest_path.display().to_string();
    let packages = select_target_packages(&graph, selection, &file_str)?;

    let target_dir = graph.root_dir.join("target");
    let _ = std::fs::create_dir_all(&target_dir);

    let mut members_processed = Vec::new();
    let mut outputs = Vec::new();
    let mut all_diags = Vec::new();

    if let Some(ref bin_name) = selection.bin {
        let (pkg, target) = find_selected_bin(&packages, bin_name, &file_str)?;
        let mut pkg_opts = options.clone();
        if pkg_opts.output_path.is_none() {
            pkg_opts.output_path = Some(target_dir.join(&target.name));
        }
        let res = compile_file_with_graph(&target.path, &pkg_opts, Some(&graph))?;
        members_processed.push(pkg.name.clone());
        outputs.push((target.name.clone(), res.output_binary));
        return Ok(WorkspaceActionReport {
            members_processed,
            lockfile_path: lock_path,
            outputs,
        });
    }

    if let Some(ref ex_name) = selection.example {
        let (pkg, target) = find_selected_example(&packages, ex_name, &file_str)?;
        let examples_dir = target_dir.join("examples");
        let _ = std::fs::create_dir_all(&examples_dir);
        let mut pkg_opts = options.clone();
        if pkg_opts.output_path.is_none() {
            pkg_opts.output_path = Some(examples_dir.join(&target.name));
        }
        let res = compile_file_with_graph(&target.path, &pkg_opts, Some(&graph))?;
        members_processed.push(pkg.name.clone());
        outputs.push((target.name.clone(), res.output_binary));
        return Ok(WorkspaceActionReport {
            members_processed,
            lockfile_path: lock_path,
            outputs,
        });
    }

    for pkg in &packages {
        let mut built_any = false;
        if !pkg.bin_targets.is_empty() {
            for bin in &pkg.bin_targets {
                if !bin.path.is_file() {
                    continue;
                }
                let mut pkg_opts = options.clone();
                if pkg_opts.output_path.is_none()
                    || graph.is_workspace
                    || pkg.bin_targets.len() > 1
                {
                    pkg_opts.output_path = Some(target_dir.join(&bin.name));
                }
                match compile_file_with_graph(&bin.path, &pkg_opts, Some(&graph)) {
                    Ok(res) => {
                        outputs.push((bin.name.clone(), res.output_binary));
                        built_any = true;
                    }
                    Err(d) => all_diags.extend(d),
                }
            }
            if let Some(ref lib) = pkg.lib_target {
                if lib.is_file() && !pkg.bin_targets.iter().any(|b| &b.path == lib) {
                    if let Err(d) = check_file_with_graph_and_options(
                        lib,
                        Some(&graph),
                        &CheckOptions::default(),
                    ) {
                        all_diags.extend(d);
                    }
                }
            }
            if built_any {
                members_processed.push(pkg.name.clone());
            }
        } else if let Some(ref lib) = pkg.lib_target {
            if lib.is_file() {
                match check_file_with_graph_and_options(
                    lib,
                    Some(&graph),
                    &CheckOptions::default(),
                ) {
                    Ok(_) => {
                        members_processed.push(pkg.name.clone());
                        outputs.push((pkg.name.clone(), None));
                    }
                    Err(d) => all_diags.extend(d),
                }
            }
        } else if pkg.entry_file.is_file() {
            match check_file_with_graph_and_options(
                &pkg.entry_file,
                Some(&graph),
                &CheckOptions::default(),
            ) {
                Ok(_) => {
                    members_processed.push(pkg.name.clone());
                    outputs.push((pkg.name.clone(), None));
                }
                Err(d) => all_diags.extend(d),
            }
        }
    }

    if !all_diags.is_empty() {
        return Err(all_diags);
    }

    Ok(WorkspaceActionReport {
        members_processed,
        lockfile_path: lock_path,
        outputs,
    })
}

/// Compiles a pre-loaded AST program (with optional test harness) into an executable binary.
fn compile_ast_to_binary(
    ast: &Program,
    origins: &[ItemOrigin],
    options: &CompileOptions,
    graph: Option<&PackageGraph>,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    if let Some(g) = graph {
        check_program_capabilities(ast, origins, g)?;
    }
    let effective_linker = resolve_effective_linker_override(options.linker.as_deref(), graph);

    let t = Instant::now();
    let typed = ichor_typeck::check_program(ast)?;
    timings.typeck_us = t.elapsed().as_micros();

    let t = Instant::now();
    ichor_borrowck::check_borrows(ast, &typed)?;
    timings.borrowck_us = t.elapsed().as_micros();

    let overflow_checks = options.overflow_checks_enabled();

    let t = Instant::now();
    let mut mir = ichor_mir::lower_program(ast, &typed);
    let prune_dead = mir.functions.len() >= 16;
    if prune_dead {
        ichor_mir::prune_unreachable_functions(&mut mir);
    }
    ichor_mir::optimize_mir_with_config(
        &mut mir,
        ichor_mir::MirOptConfig {
            opt_level: options.opt_level,
            overflow_checks,
        },
    );
    if prune_dead && options.opt_level > 0 {
        ichor_mir::prune_unreachable_functions(&mut mir);
    }
    timings.mir_us = t.elapsed().as_micros();

    let out_path = options
        .output_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("a.out"));

    let t = Instant::now();
    let codegen_res = ichor_codegen::compile_to_executable(
        &mir,
        &out_path,
        CodegenOptions {
            backend: options.backend,
            opt_level: options.opt_level,
            lto: options.lto,
            pgo: options.pgo.clone(),
            target: options.target.clone(),
            linker: effective_linker,
            sanitizer: options.sanitizer,
            overflow_checks: options.overflow_checks,
            codegen_units: None,
            thinlto_cache_dir: None,
            link_options: options.link_options.clone(),
        },
    )
    .map_err(|d| vec![d])?;
    timings.codegen_us = t.elapsed().as_micros();
    timings.total_us = total_start.elapsed().as_micros();

    Ok(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path),
        backend_used: Some(codegen_res.backend),
        timings,
    })
}

/// Discovers `@test` / `#[test]` functions in `file_path` (or falls back to `fn main` if none
/// exist), synthesizes a test runner `main`, compiles, and executes it.
fn run_test_file_with_discovery(
    file_path: &Path,
    out_bin: &Path,
    label: &str,
    options: &CompileOptions,
    graph: Option<&PackageGraph>,
    only_if_annotated: bool,
) -> Result<Option<Vec<String>>, Vec<Diagnostic>> {
    let mut timings = PhaseTimings::default();
    let (mut ast, mut origins, _) =
        load_program_with_imports(file_path, graph, true, &mut timings)?;

    let test_fns: Vec<String> = ast
        .items
        .iter()
        .filter_map(|it| match it {
            Item::Function(f) if f.attrs.iter().any(|a| a.name == "test") => Some(f.name.clone()),
            _ => None,
        })
        .collect();

    if test_fns.is_empty() {
        if only_if_annotated {
            return Ok(None);
        }
        // Legacy test file with explicit `fn main()`
        let mut test_opts = options.clone();
        test_opts.output_path = Some(out_bin.to_path_buf());
        compile_file_with_graph(file_path, &test_opts, graph)?;
        let status = std::process::Command::new(out_bin).status_retry();
        match status {
            Ok(st) if st.success() => return Ok(Some(vec![label.to_string()])),
            Ok(st) => {
                return Err(vec![Diagnostic::error(
                    "E0505",
                    format!(
                        "test `{}` exited with non-zero status {:?}",
                        label,
                        st.code()
                    ),
                    Span::dummy(),
                )
                .with_file(file_path.display().to_string())]);
            }
            Err(e) => {
                return Err(vec![Diagnostic::error(
                    "E0505",
                    format!("failed to execute test `{}`: {}", label, e),
                    Span::dummy(),
                )
                .with_file(file_path.display().to_string())]);
            }
        }
    }

    // Strip any existing `fn main` so our synthesized test runner `main` takes over cleanly.
    let mut kept_items = Vec::with_capacity(ast.items.len() + 1);
    let mut kept_origins = Vec::with_capacity(origins.len() + 1);
    for (it, orig) in ast.items.into_iter().zip(origins) {
        if matches!(&it, Item::Function(f) if f.name == "main") {
            continue;
        }
        kept_items.push(it);
        kept_origins.push(orig);
    }

    // Synthesize `fn main() -> i64` that invokes every `@test` function and prints results.
    let mut harness_src = String::from("fn main() -> i64 {\n");
    for tf in &test_fns {
        harness_src.push_str(&format!("    {}();\n", tf));
        harness_src.push_str(&format!("    println_str(\"test {} ... ok\");\n", tf));
    }
    harness_src.push_str("    0\n}\n");

    let tokens = ichor_lexer::lex(&harness_src)?;
    let harness_prog =
        ichor_parser::parse_with_module_id(&tokens, ichor_ast::ModuleId::TEST_HARNESS)?;
    for it in harness_prog.items {
        kept_items.push(it);
        kept_origins.push(ItemOrigin {
            file_path: file_path.display().to_string(),
            is_std: false,
            loaded_via_mod: false,
            mod_name: None,
        });
    }
    ast.items = kept_items;
    origins = kept_origins;

    let mut test_opts = options.clone();
    test_opts.output_path = Some(out_bin.to_path_buf());
    compile_ast_to_binary(&ast, &origins, &test_opts, graph)?;

    let status = std::process::Command::new(out_bin).status_retry();
    match status {
        Ok(st) if st.success() => Ok(Some(test_fns)),
        Ok(st) => Err(vec![Diagnostic::error(
            "E0505",
            format!(
                "test `{}` failed with exit status {:?}",
                label,
                st.code()
            ),
            Span::dummy(),
        )
        .with_file(file_path.display().to_string())]),
        Err(e) => Err(vec![Diagnostic::error(
            "E0505",
            format!("failed to execute test `{}`: {}", label, e),
            Span::dummy(),
        )
        .with_file(file_path.display().to_string())]),
    }
}

/// Discovers and runs `@test` / `#[test]` functions (or `fn main`) in a single `.ichor` file.
pub fn test_single_file(
    file_path: &Path,
    options: &CompileOptions,
) -> Result<Vec<String>, Vec<Diagnostic>> {
    validate_source_path(file_path).map_err(|e| {
        vec![Diagnostic::error("E0123", e, Span::dummy()).with_file(file_path.display().to_string())]
    })?;
    let stem = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("test");
    let out_bin = std::env::temp_dir().join(format!("ichor_test_{}_{}", stem, std::process::id()));
    let label = file_path.display().to_string();
    let res = run_test_file_with_discovery(file_path, &out_bin, &label, options, None, false);
    let _ = std::fs::remove_file(&out_bin);
    res.map(|opt| opt.unwrap_or_default())
}

/// Tests a single package or all members of a workspace (running `@test`/`#[test]` functions
/// in `src/` and `tests/`, as well as standalone `tests/*.ichor` test binaries).
pub fn test_workspace(
    manifest_path: &Path,
    options: &CompileOptions,
    resolve_opts: &ResolveOptions,
) -> Result<WorkspaceActionReport, Vec<Diagnostic>> {
    let mut dev_resolve = resolve_opts.clone();
    dev_resolve.include_dev = true;
    let graph = PackageGraph::resolve_with_options(manifest_path, &dev_resolve)
        .map_err(|d| vec![d])?;
    let lock_path = verify_lockfile_if_locked(&graph, resolve_opts)?;
    if !resolve_opts.locked && !lock_path.is_file() {
        let lock = Lockfile::from_graph(&graph);
        let _ = std::fs::write(&lock_path, lock.to_toml_string());
    }

    let targets: Vec<String> = if graph.is_workspace {
        graph.workspace_members.clone()
    } else {
        graph
            .root_package()
            .map(|p| vec![p.id.clone()])
            .unwrap_or_default()
    };

    let test_bin_dir = graph.root_dir.join("target").join("tests");
    let _ = std::fs::create_dir_all(&test_bin_dir);

    let mut members_processed = Vec::new();
    let mut outputs = Vec::new();
    let mut all_diags = Vec::new();

    for name in &targets {
        let Some(pkg) = graph.packages.get(name) else {
            continue;
        };
        // 1. Check member's main/lib entry and run any inline `@test` / `#[test]` functions
        if pkg.entry_file.is_file() {
            if let Err(d) = check_file_with_graph_and_options(
                &pkg.entry_file,
                Some(&graph),
                &CheckOptions::default(),
            ) {
                all_diags.extend(d);
                continue;
            }
            let out_bin = test_bin_dir.join(format!("{}_unit", pkg.name));
            match run_test_file_with_discovery(
                &pkg.entry_file,
                &out_bin,
                &format!("{}::unit", pkg.name),
                options,
                Some(&graph),
                true,
            ) {
                Ok(Some(_)) => {
                    outputs.push((format!("{}::unit", pkg.name), Some(out_bin)));
                }
                Ok(None) => {}
                Err(d) => all_diags.extend(d),
            }
        }
        // 2. Discover and execute any `tests/*.ichor` test files in this member
        let tests_dir = pkg.root_dir.join("tests");
        if tests_dir.is_dir() {
            if let Ok(test_files) = discover_source_files(&tests_dir) {
                for tf in test_files {
                    let stem = tf
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("test");
                    let out_bin = test_bin_dir.join(format!("{}_{}", pkg.name, stem));
                    let label = format!("{}::{}", pkg.name, stem);
                    match run_test_file_with_discovery(
                        &tf,
                        &out_bin,
                        &label,
                        options,
                        Some(&graph),
                        false,
                    ) {
                        Ok(Some(_)) => {
                            outputs.push((label, Some(out_bin)));
                        }
                        Ok(None) => {}
                        Err(d) => all_diags.extend(d),
                    }
                }
            }
        }
        members_processed.push(pkg.name.clone());
    }

    if !all_diags.is_empty() {
        return Err(all_diags);
    }

    Ok(WorkspaceActionReport {
        members_processed,
        lockfile_path: lock_path,
        outputs,
    })
}

/// Compiles a package rooted at `manifest_path` (`ichor.toml`).
pub fn compile_package(
    manifest_path: &Path,
    options: &CompileOptions,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let graph = PackageGraph::resolve(manifest_path).map_err(|d| vec![d])?;
    let entry = graph
        .root_package()
        .ok_or_else(|| {
            vec![Diagnostic::error(
                "E0504",
                "virtual workspace has no root `[package]`; use `build_workspace` or specify a member manifest",
                Span::dummy(),
            )
            .with_file(manifest_path.display().to_string())]
        })?
        .entry_file
        .clone();
    compile_file_with_graph(&entry, options, Some(&graph))
}

/// Resolves and compiles a runnable binary package from `manifest_path` (`ichor.toml`),
/// supporting both single binary packages and workspaces with a binary member.
pub fn compile_package_for_run(
    manifest_path: &Path,
    options: &CompileOptions,
    resolve_opts: &ResolveOptions,
) -> Result<(PathBuf, CompileResult), Vec<Diagnostic>> {
    compile_package_for_run_with_selection(
        manifest_path,
        options,
        resolve_opts,
        &TargetSelection::default(),
    )
}

/// Resolves and compiles a runnable binary or example target from `manifest_path` (`ichor.toml`),
/// enforcing `--locked` lockfile verification and explicit `-p`/`--bin`/`--example` selection.
pub fn compile_package_for_run_with_selection(
    manifest_path: &Path,
    options: &CompileOptions,
    resolve_opts: &ResolveOptions,
    selection: &TargetSelection,
) -> Result<(PathBuf, CompileResult), Vec<Diagnostic>> {
    let graph = PackageGraph::resolve_with_options(manifest_path, resolve_opts)
        .map_err(|d| vec![d])?;
    verify_lockfile_if_locked(&graph, resolve_opts)?;
    let file_str = manifest_path.display().to_string();
    let packages = select_target_packages(&graph, selection, &file_str)?;

    let entry = if let Some(ref ex_name) = selection.example {
        let (_pkg, target) = find_selected_example(&packages, ex_name, &file_str)?;
        target.path.clone()
    } else if let Some(ref bin_name) = selection.bin {
        let (_pkg, target) = find_selected_bin(&packages, bin_name, &file_str)?;
        target.path.clone()
    } else {
        let mut bins: Vec<(String, String, PathBuf)> = Vec::new();
        for pkg in &packages {
            for bin in &pkg.bin_targets {
                if bin.path.is_file() {
                    bins.push((pkg.name.clone(), bin.name.clone(), bin.path.clone()));
                }
            }
        }
        match bins.len() {
            0 => {
                return Err(vec![Diagnostic::error(
                    "E0504",
                    if graph.is_workspace {
                        "workspace has no runnable binary target".to_string()
                    } else if let Some(pkg) = packages.first() {
                        format!(
                            "package `{}` (`{}`) is a library with no binary target",
                            pkg.name,
                            pkg.entry_file.display()
                        )
                    } else {
                        "manifest has no runnable binary target".to_string()
                    },
                    Span::dummy(),
                )
                .with_file(&file_str)
                .with_note(
                    "run `ichor test` or `ichor check` for library packages, or specify `--bin <name>` / `--example <name>`",
                    None,
                )]);
            }
            1 => bins.remove(0).2,
            _ => {
                let names: Vec<String> = bins
                    .iter()
                    .map(|(pkg_name, bin_name, _)| {
                        if graph.is_workspace {
                            format!("{} ({})", bin_name, pkg_name)
                        } else {
                            bin_name.clone()
                        }
                    })
                    .collect();
                let hint = if graph.is_workspace {
                    "specify `--bin <name>` or `-p <package>` to choose a target"
                } else {
                    "specify `--bin <name>` to choose a binary target"
                };
                return Err(vec![Diagnostic::error(
                    "E0504",
                    format!(
                        "multiple runnable binary targets found ({}); {}",
                        names.join(", "),
                        hint
                    ),
                    Span::dummy(),
                )
                .with_file(&file_str)]);
            }
        }
    };

    if !entry.is_file() {
        return Err(vec![Diagnostic::error(
            "E0504",
            format!("selected target file `{}` does not exist", entry.display()),
            Span::dummy(),
        )
        .with_file(&file_str)]);
    }

    let res = compile_file_with_graph(&entry, options, Some(&graph))?;
    Ok((entry, res))
}

/// Audits a package rooted at `manifest_path` (`ichor.toml`), returning the resolved
/// `PackageGraph`, human-readable audit report, and optional `Lockfile`.
pub fn audit_package(
    manifest_path: &Path,
    write_lock: bool,
) -> Result<(PackageGraph, String, Lockfile), Vec<Diagnostic>> {
    let graph = PackageGraph::resolve(manifest_path).map_err(|d| vec![d])?;
    let report = format_audit_report(&graph);
    let lock = Lockfile::from_graph(&graph);
    if write_lock {
        let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
        if let Err(e) = std::fs::write(&lock_path, lock.to_toml_string()) {
            return Err(vec![Diagnostic::error(
                "E0504",
                format!("failed to write `{}`: {}", lock_path.display(), e),
                Span::dummy(),
            )
            .with_file(lock_path.display().to_string())]);
        }
    }
    Ok((graph, report, lock))
}

/// Runs static checking on a `.ichor` file, resolving any `import` declarations,
/// automatically enforcing the nearest ancestor `ichor.toml` capability manifest if present,
/// and recovering across syntax, type, and borrow errors in a single pass.
pub fn check_file(path: &Path) -> Result<PhaseTimings, Vec<Diagnostic>> {
    check_file_with_options(path, &CheckOptions::default())
}

/// Runs static checking on a `.ichor` file with configurable diagnostic collection options.
pub fn check_file_with_options(
    path: &Path,
    options: &CheckOptions,
) -> Result<PhaseTimings, Vec<Diagnostic>> {
    check_file_with_cache(path, None, options).map(|(timings, _)| timings)
}

/// Runs static checking on a `.ichor` file using the red-green parallel query frontend,
/// optionally loading and persisting the incremental query cache in `cache_dir`.
pub fn check_file_with_cache(
    path: &Path,
    cache_dir: Option<&Path>,
    options: &CheckOptions,
) -> Result<(PhaseTimings, QueryStats), Vec<Diagnostic>> {
    let graph = match discover_manifest(path) {
        Some(mp) => Some(PackageGraph::resolve(&mp).map_err(|d| vec![d])?),
        None => None,
    };
    let out = check_file_incremental_with_graph(path, cache_dir, graph.as_ref(), options);
    let timings = PhaseTimings {
        lex_us: out.timings.lex_us,
        parse_us: out.timings.parse_us,
        typeck_us: out.timings.typeck_us,
        borrowck_us: out.timings.borrowck_us,
        mir_us: 0,
        codegen_us: 0,
        link_us: 0,
        linker_used: None,
        total_us: out.timings.total_us,
        cache_hit: false,
        modules_cached: 0,
        modules_recompiled: 0,
    };
    if out.diagnostics.is_empty() {
        Ok((timings, out.stats))
    } else {
        Err(out.diagnostics)
    }
}

/// Runs the query-based red-green parallel frontend directly and returns full telemetry
/// (`QueryStats`, timings, and deterministic diagnostics).
pub fn check_file_incremental(
    path: &Path,
    cache_dir: Option<&Path>,
    options: &CheckOptions,
) -> FrontendCheckOutput {
    check_file_incremental_with_graph(path, cache_dir, None, options)
}

/// Runs the query-based red-green parallel frontend with optional manifest `PackageGraph`
/// resolution, enforcing manifest capabilities and external `mod` visibility over cached ASTs.
pub(crate) fn check_file_incremental_with_graph(
    path: &Path,
    cache_dir: Option<&Path>,
    graph: Option<&PackageGraph>,
    options: &CheckOptions,
) -> FrontendCheckOutput {
    let query_opts = FrontendCheckOptions {
        cache_dir: cache_dir.map(|p| p.to_path_buf()),
        compiler_version: active_toolchain_version().to_string(),
        max_errors_per_file: options.max_errors_per_file,
        parallel: true,
    };
    let frontend = match &query_opts.cache_dir {
        Some(dir) => IncrementalFrontend::load_or_new(dir, &query_opts.compiler_version),
        None => IncrementalFrontend::new(query_opts.compiler_version.clone()),
    };
    let resolver = |cur: &Path, mod_path: &[String], span: Span| {
        resolve_import_path_flexible(cur, mod_path, span, graph)
    };
    let mut out = frontend.check_project(path, &resolver, &query_opts);

    let mut extra_diags = Vec::new();
    if let Some(g) = graph {
        let empty_std_paths = HashSet::new();
        if let Err(cap_diags) =
            check_incremental_capabilities(&frontend, &out.topo_order, &empty_std_paths, g)
        {
            extra_diags.extend(cap_diags);
        }
    }

    if let Err(vis_diags) = check_incremental_module_visibility(&frontend, &out.topo_order) {
        extra_diags.extend(vis_diags);
    }

    if !extra_diags.is_empty() {
        let mut collector =
            DiagnosticCollector::with_max_errors_per_file(options.max_errors_per_file);
        collector.extend(out.diagnostics);
        collector.extend(extra_diags);
        out.diagnostics = collector.finalize();
    }

    if let Some(dir) = &query_opts.cache_dir {
        let _ = frontend.save_to_dir(dir);
    }
    out
}

pub(crate) fn check_file_with_graph_and_options(
    path: &Path,
    graph: Option<&PackageGraph>,
    options: &CheckOptions,
) -> Result<PhaseTimings, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();
    let entry_file = path.display().to_string();

    let (ast, origins, _, front_diags) = load_program_with_imports_lossy(path, graph, &mut timings);
    let mut collector = DiagnosticCollector::with_max_errors_per_file(options.max_errors_per_file);
    collector.extend(front_diags);

    if let Some(g) = graph {
        if let Err(cap_diags) = check_program_capabilities(&ast, &origins, g) {
            collector.extend(cap_diags);
        }
    }

    let t = Instant::now();
    let (typed, type_diags) = ichor_typeck::check_program_lossy(&ast);
    timings.typeck_us = t.elapsed().as_micros();
    for d in type_diags {
        collector.push(d.with_file(entry_file.clone()));
    }

    let t = Instant::now();
    if let Err(borrow_diags) = ichor_borrowck::check_borrows(&ast, &typed) {
        for d in borrow_diags {
            collector.push(d.with_file(entry_file.clone()));
        }
    }
    timings.borrowck_us = t.elapsed().as_micros();

    timings.total_us = total_start.elapsed().as_micros();
    let final_diags = collector.finalize();
    if final_diags.is_empty() {
        Ok(timings)
    } else {
        Err(final_diags)
    }
}

/// Runs the full compilation pipeline on a `.ichor` file, resolving any `import` declarations
/// and automatically enforcing the nearest ancestor `ichor.toml` capability manifest if present.
pub fn compile_file(
    path: &Path,
    options: &CompileOptions,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let graph = match discover_manifest(path) {
        Some(mp) => Some(PackageGraph::resolve(&mp).map_err(|d| vec![d])?),
        None => None,
    };
    compile_file_with_graph(path, options, graph.as_ref())
}

pub(crate) fn compile_file_with_graph(
    path: &Path,
    options: &CompileOptions,
    graph: Option<&PackageGraph>,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    // For token emission on a single file, delegate directly to compile_source
    if options.emit == EmitKind::Tokens {
        let src = load_source_file(path)
            .map_err(|e| vec![Diagnostic::error("E0123", e, Span::dummy())])?;
        return compile_source(&src, options);
    }

    let effective_linker = resolve_effective_linker_override(options.linker.as_deref(), graph);

    // Always validate an explicit linker override upfront so invalid `--linker`,
    // `ICHOR_LINKER`, or `[build].linker` values consistently fail with E0436.
    if options.emit == EmitKind::Binary {
        if let Some(ref spec) = effective_linker {
            resolve_linker(Some(spec.as_str())).map_err(|d| vec![d])?;
        }
        if options.backend == Backend::Native {
            #[cfg(feature = "backend-native")]
            {
                validate_native_target().map_err(|d| vec![d])?;
            }
            #[cfg(not(feature = "backend-native"))]
            {
                return Err(vec![disabled_backend_error(Backend::Native)]);
            }
        }
    }

    // Module-level incremental cache path for `--dev --cache`:
    // Prefer incremental `native-elf64` (in-process linking, 0ms link) on Linux x86_64
    // when no explicit linker override is set, falling back cleanly to incremental Cranelift `.o`.
    #[cfg(feature = "backend-native")]
    let can_try_incremental_native = native_host_supported()
        && options.emit == EmitKind::Binary
        && options.cache_dir.is_some()
        && !options.test_mode
        && !options.sanitizer.is_enabled()
        && effective_linker.is_none()
        && options.link_options.is_empty()
        && options.lto == LtoMode::None
        && matches!(options.pgo, PgoMode::None)
        && options.target.target_cpu.is_none()
        && options.target.target_features.is_empty()
        && (options.backend == Backend::Native
            || (options.backend == Backend::Auto && options.opt_level == 0));
    #[cfg(not(feature = "backend-native"))]
    let can_try_incremental_native = false;

    let can_try_incremental_cranelift =
        cfg!(all(feature = "backend-cranelift", feature = "backend-c"))
            && options.emit == EmitKind::Binary
            && options.cache_dir.is_some()
            && !options.test_mode
            && !options.sanitizer.is_enabled()
            && options.lto == LtoMode::None
            && matches!(options.pgo, PgoMode::None)
            && (options.backend == Backend::Cranelift
                || (options.backend == Backend::Auto
                    && options.opt_level == 0
                    && options.target.target_cpu.is_none()
                    && options.target.target_features.is_empty()));

    #[cfg_attr(
        not(any(
            feature = "backend-native",
            all(feature = "backend-cranelift", feature = "backend-c")
        )),
        allow(unused_mut)
    )]
    let mut fallback_ast_and_key: Option<(Program, u64)> = None;
    #[cfg(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    ))]
    if can_try_incremental_native || can_try_incremental_cranelift {
        match try_compile_incremental_dev(
            path,
            options,
            graph,
            effective_linker.as_deref(),
            can_try_incremental_native,
            can_try_incremental_cranelift,
            total_start,
        )? {
            IncrementalDevOutcome::Compiled(res) => return Ok(*res),
            IncrementalDevOutcome::FallbackWholeProgram {
                ast,
                full_bin_key,
                frontend_timings,
            } => {
                timings = frontend_timings;
                fallback_ast_and_key = Some((ast, full_bin_key));
            }
        }
    }
    #[cfg(not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )))]
    let _ = (can_try_incremental_native, can_try_incremental_cranelift);

    let (ast, full_bin_key) = if let Some((fallback_ast, key)) = fallback_ast_and_key {
        (fallback_ast, key)
    } else {
        let (ast, origins, module_fingerprints) =
            load_program_with_imports(path, graph, options.test_mode, &mut timings)?;

        if let Some(g) = graph {
            check_program_capabilities(&ast, &origins, g)?;
        }

        let compiler_version = active_toolchain_version();
        let build_cfg = BuildConfigFingerprint::from_compile_options(
            &compiler_version,
            options,
            effective_linker.as_deref(),
        );
        let key = compute_full_bin_cache_key(&build_cfg, &module_fingerprints);

        if options.emit == EmitKind::Binary {
            if let (Some(cache_dir), Some(out_path)) = (&options.cache_dir, &options.output_path) {
                let cached = cache_dir.join(format!("{:016x}.bin", key));
                if cached.exists() && link_or_copy_binary(&cached, out_path).is_ok() {
                    touch_cache_file(&cached);
                    timings.cache_hit = true;
                    timings.total_us = total_start.elapsed().as_micros();
                    return Ok(CompileResult {
                        emitted_text: None,
                        output_binary: Some(out_path.clone()),
                        backend_used: Some(options.backend),
                        timings,
                    });
                }
            }
        }

        (ast, key)
    };

    if options.emit == EmitKind::Ast {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(format!("{:#?}", ast)),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }

    let t = Instant::now();
    let typed = ichor_typeck::check_program(&ast)?;
    timings.typeck_us = t.elapsed().as_micros();

    let t = Instant::now();
    ichor_borrowck::check_borrows(&ast, &typed)?;
    timings.borrowck_us = t.elapsed().as_micros();

    let overflow_checks = options.overflow_checks_enabled();

    let t = Instant::now();
    let mut mir = ichor_mir::lower_program(&ast, &typed);
    let prune_dead = options.emit == EmitKind::Binary && mir.functions.len() >= 16;
    if prune_dead {
        ichor_mir::prune_unreachable_functions(&mut mir);
    }
    ichor_mir::optimize_mir_with_config(
        &mut mir,
        ichor_mir::MirOptConfig {
            opt_level: options.opt_level,
            overflow_checks,
        },
    );
    if prune_dead && options.opt_level > 0 {
        ichor_mir::prune_unreachable_functions(&mut mir);
    }
    timings.mir_us = t.elapsed().as_micros();

    if options.emit == EmitKind::Mir {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(mir.to_string()),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }

    if options.emit == EmitKind::Layout {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(ichor_mir::format_layouts(&mir)),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }

    if options.emit == EmitKind::C {
        let t = Instant::now();
        let c_code = ichor_codegen::try_emit_c_source_with_options(&mir, overflow_checks)
            .map_err(|d| vec![d])?;
        timings.codegen_us = t.elapsed().as_micros();
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(c_code),
            output_binary: None,
            backend_used: Some(Backend::C),
            timings,
        });
    }

    if options.emit == EmitKind::LlvmIr {
        let t = Instant::now();
        let ll_ir = ichor_codegen::try_emit_llvm_ir_with_options(
            &mir,
            &options.target,
            overflow_checks,
        )
        .map_err(|d| vec![d])?;
        timings.codegen_us = t.elapsed().as_micros();
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(ll_ir),
            output_binary: None,
            backend_used: Some(Backend::Llvm),
            timings,
        });
    }

    if options.emit == EmitKind::Clif {
        let t = Instant::now();
        let clif_ir =
            ichor_codegen::emit_clif_ir_with_options(&mir, options.opt_level, overflow_checks)
                .map_err(|d| vec![d])?;
        timings.codegen_us = t.elapsed().as_micros();
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(clif_ir),
            output_binary: None,
            backend_used: Some(Backend::Cranelift),
            timings,
        });
    }

    let out_path = options
        .output_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("a.out"));

    let cg_res = ichor_codegen::compile_to_executable(
        &mir,
        &out_path,
        CodegenOptions {
            backend: options.backend,
            opt_level: options.opt_level,
            lto: options.lto,
            pgo: options.pgo.clone(),
            target: options.target.clone(),
            linker: effective_linker.clone(),
            sanitizer: options.sanitizer,
            overflow_checks: options.overflow_checks,
            codegen_units: None,
            thinlto_cache_dir: None,
            link_options: options.link_options.clone(),
        },
    )
    .map_err(|d| vec![d])?;
    timings.codegen_us = cg_res.codegen_us;
    timings.link_us = cg_res.link_us;
    timings.linker_used = cg_res.linker_used;

    if let Some(cache_dir) = &options.cache_dir {
        if std::fs::create_dir_all(cache_dir).is_ok() {
            let cached = cache_dir.join(format!("{:016x}.bin", full_bin_key));
            let _ = link_or_copy_binary(&out_path, &cached);
            prune_cache_dir_with_env(cache_dir, &[cached]);
        }
    }

    timings.total_us = total_start.elapsed().as_micros();
    Ok(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path),
        backend_used: Some(cg_res.backend),
        timings,
    })
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn is_valid_cached_object(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() < 64 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        let mut magic = [0u8; 4];
        if f.read_exact(&mut magic).is_err() {
            return false;
        }
        magic == [0x7f, b'E', b'L', b'F']
    }
    #[cfg(target_os = "macos")]
    {
        let Ok(mut f) = std::fs::File::open(path) else {
            return false;
        };
        let mut magic = [0u8; 4];
        if f.read_exact(&mut magic).is_err() {
            return false;
        }
        // Mach-O 64-bit little-endian (MH_MAGIC_64 = 0xfeedfacf)
        magic == [0xcf, 0xfa, 0xed, 0xfe]
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        true
    }
}

/// Default maximum total size (256 MiB) for `.ichor-cache/` build artifacts.
pub const DEFAULT_CACHE_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Default maximum number of cached build artifact files in `.ichor-cache/`.
pub const DEFAULT_CACHE_MAX_ENTRIES: usize = 512;
/// Environment variable overriding `DEFAULT_CACHE_MAX_BYTES`.
pub const CACHE_MAX_BYTES_ENV_VAR: &str = "ICHOR_CACHE_MAX_BYTES";

/// Default build interval between periodic cache pruning scans under default limits.
pub const DEFAULT_CACHE_PRUNE_INTERVAL: u64 = 32;

/// Environment variable overriding `DEFAULT_CACHE_PRUNE_INTERVAL`.
pub const CACHE_PRUNE_INTERVAL_ENV_VAR: &str = "ICHOR_CACHE_PRUNE_INTERVAL";

/// Minimum age before `touch_cache_file` updates a cached artifact's `mtime` (`utimensat`).
const CACHE_TOUCH_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(60);

fn configured_cache_limits() -> (u64, usize) {
    let max_bytes = std::env::var(CACHE_MAX_BYTES_ENV_VAR)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CACHE_MAX_BYTES);
    (max_bytes, DEFAULT_CACHE_MAX_ENTRIES)
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn configured_prune_interval() -> u64 {
    std::env::var(CACHE_PRUNE_INTERVAL_ENV_VAR)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|n| n.max(1))
        .unwrap_or(DEFAULT_CACHE_PRUNE_INTERVAL)
}

/// Updates the modification time of a cached artifact on a cache hit only when its existing
/// `mtime` is older than 60 seconds, keeping LRU ordering fresh while avoiding `utimensat`
/// syscalls on warm hits. All errors are benignly ignored.
fn touch_cache_file(path: &Path) {
    let now = SystemTime::now();
    if let Ok(meta) = std::fs::metadata(path) {
        if let Ok(mtime) = meta.modified() {
            if now
                .duration_since(mtime)
                .map(|age| age < CACHE_TOUCH_MIN_AGE)
                .unwrap_or(true)
            {
                return;
            }
        }
    }
    if let Ok(file) = std::fs::File::open(path) {
        if file.set_modified(now).is_ok() {
            return;
        }
    }
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(now);
    }
}

/// Updates `mtime` on an already-opened cached file handle only if its `mtime` is older than 60s.
#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn touch_open_cache_file_with_meta_if_stale(
    file: &std::fs::File,
    meta: &std::fs::Metadata,
    path: &Path,
) {
    let now = SystemTime::now();
    if let Ok(mtime) = meta.modified() {
        if now
            .duration_since(mtime)
            .map(|age| age < CACHE_TOUCH_MIN_AGE)
            .unwrap_or(true)
        {
            return;
        }
    }
    if file.set_modified(now).is_ok() {
        return;
    }
    if let Ok(wfile) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = wfile.set_modified(now);
    }
}

/// Purely lexical path normalization (resolves `.` and `..` without touching the filesystem).
fn normalize_lexical_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Normalizes `path` relative to `cache_dir` using purely lexical operations (zero `readlink`
/// syscalls) so protected-path matching in `prune_cache_dir` never invokes `canonicalize`.
fn normalize_cache_rel_path(norm_cache_dir: &Path, path: &Path) -> PathBuf {
    let norm = normalize_lexical_path(path);
    if let Ok(rel) = norm.strip_prefix(norm_cache_dir) {
        rel.to_path_buf()
    } else {
        norm
    }
}

/// Prunes old `.bin`, `objects/*.o`, and `native-objects/*.nat` cache artifacts from `cache_dir`
/// in ascending modification-time order (LRU) until total size and entry count stay within
/// `max_bytes` and `max_entries`.
///
/// Always skips `query-index.bin`, `query-cache.bin`, any path in `protected_paths`, and temporary
/// `.*.tmp` files. Treats `ErrorKind::NotFound` and other I/O errors as benign so pruning never
/// fails a compile.
pub fn prune_cache_dir(
    cache_dir: &Path,
    protected_paths: &[PathBuf],
    max_bytes: u64,
    max_entries: usize,
) {
    let norm_cache_dir = normalize_lexical_path(cache_dir);
    let mut protected_set: HashSet<PathBuf> = HashSet::with_capacity(protected_paths.len());
    for p in protected_paths {
        protected_set.insert(normalize_cache_rel_path(&norm_cache_dir, p));
    }

    struct CacheEntry {
        path: PathBuf,
        size: u64,
        mtime: SystemTime,
    }

    let mut evictable: Vec<CacheEntry> = Vec::new();
    let mut total_bytes: u64 = 0;
    let mut total_entries: usize = 0;

    let scan_dirs: [(PathBuf, &str); 3] = [
        (cache_dir.to_path_buf(), "bin"),
        (cache_dir.join("objects"), "o"),
        (cache_dir.join("native-objects"), "nat"),
    ];

    for (dir, required_ext) in scan_dirs {
        let entries = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            // Skip temporary atomic-write files (`.*.tmp`), `query-index.bin`, `query-cache.delta`, and `query-cache.bin`
            if file_name == ichor_query::CACHE_INDEX_FILENAME
                || file_name == ichor_query::CACHE_DELTA_FILENAME
                || file_name == ichor_query::LEGACY_CACHE_FILENAME
                || (file_name.starts_with('.') && file_name.ends_with(".tmp"))
            {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some(required_ext) {
                continue;
            }
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if !meta.is_file() {
                continue;
            }
            let size = meta.len();
            total_bytes = total_bytes.saturating_add(size);
            total_entries = total_entries.saturating_add(1);

            let norm_rel = normalize_cache_rel_path(&norm_cache_dir, &path);
            if protected_set.contains(&norm_rel) {
                continue;
            }

            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            evictable.push(CacheEntry { path, size, mtime });
        }
    }

    if total_bytes <= max_bytes && total_entries <= max_entries {
        return;
    }

    evictable.sort_by(|a, b| a.mtime.cmp(&b.mtime).then_with(|| a.path.cmp(&b.path)));

    for entry in evictable {
        if total_bytes <= max_bytes && total_entries <= max_entries {
            break;
        }
        match std::fs::remove_file(&entry.path) {
            Ok(()) => {
                total_bytes = total_bytes.saturating_sub(entry.size);
                total_entries = total_entries.saturating_sub(1);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                total_bytes = total_bytes.saturating_sub(entry.size);
                total_entries = total_entries.saturating_sub(1);
            }
            Err(_) => {}
        }
    }
}

fn prune_cache_dir_with_env(cache_dir: &Path, protected_paths: &[PathBuf]) {
    let (max_bytes, max_entries) = configured_cache_limits();
    prune_cache_dir(cache_dir, protected_paths, max_bytes, max_entries);
}

/// Budgeted cache pruning for warm incremental builds: only scans `cache_dir` when new files were
/// written AND either `ICHOR_CACHE_MAX_BYTES` is explicitly configured, the configurable build
/// interval (`ICHOR_CACHE_PRUNE_INTERVAL`, default 32) is reached, or the active artifact count
/// approaches `DEFAULT_CACHE_MAX_ENTRIES`.
#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn prune_cache_dir_budgeted(
    cache_dir: &Path,
    protected_paths: &[PathBuf],
    wrote_new_files: bool,
    revision: u64,
) {
    if !wrote_new_files {
        return;
    }
    if std::env::var(CACHE_MAX_BYTES_ENV_VAR).is_ok() {
        prune_cache_dir_with_env(cache_dir, protected_paths);
        return;
    }
    let interval = configured_prune_interval();
    if revision.is_multiple_of(interval)
        || protected_paths.len().saturating_mul(2) >= DEFAULT_CACHE_MAX_ENTRIES
    {
        prune_cache_dir_with_env(cache_dir, protected_paths);
    }
}

fn write_file_atomic(dest: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let tid = format!("{:?}", std::thread::current().id())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let file_name = dest
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("obj.o");
    let tmp = dest.with_file_name(format!(".{}.{}.{}.tmp", file_name, pid, tid));
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Hard-links `src` to `dst` (unlinking any existing `dst` first so shared inodes are never
/// mutated in place), falling back to an atomic copy across filesystems (`EXDEV`).
fn link_or_copy_binary(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    if src == dst {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let _ = std::fs::remove_file(dst);
    match std::fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            let bytes = std::fs::read(src)?;
            write_file_atomic(dst, &bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(src) {
                    let _ = std::fs::set_permissions(dst, meta.permissions());
                } else {
                    let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o755));
                }
            }
            Ok(())
        }
    }
}

/// Canonical, length-prefixed, version-tagged build configuration fingerprint
/// shared across all binary, module-object, native-module, and specialization cache keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfigFingerprint {
    pub compiler_version: String,
    pub target_triple: String,
    pub target_arch: String,
    pub target_os: String,
    pub target_platform: TargetPlatform,
    pub backend: Backend,
    pub opt_level: u8,
    pub overflow_checks: bool,
    pub target: TargetConfig,
    pub lto: LtoMode,
    pub pgo: PgoMode,
    pub sanitizer: SanitizerMode,
    pub test_mode: bool,
    pub linker: Option<String>,
    pub link_options: LinkOptions,
}

impl BuildConfigFingerprint {
    pub fn from_compile_options(
        compiler_version: &str,
        options: &CompileOptions,
        effective_linker: Option<&str>,
    ) -> Self {
        Self {
            compiler_version: compiler_version.to_string(),
            target_triple: ichor_codegen::host_target_triple(),
            target_arch: std::env::consts::ARCH.to_string(),
            target_os: std::env::consts::OS.to_string(),
            target_platform: TargetPlatform::host(),
            backend: options.backend,
            opt_level: options.opt_level,
            overflow_checks: options.overflow_checks_enabled(),
            target: options.target.clone(),
            lto: options.lto,
            pgo: options.pgo.clone(),
            sanitizer: options.sanitizer,
            test_mode: options.test_mode,
            linker: effective_linker.map(|s| s.to_string()),
            link_options: options.link_options.clone(),
        }
    }

    pub fn write_to_hasher(&self, h: &mut Hasher128) {
        h.write_str("ichor-build-cfg-v1");
        h.write_str(&self.compiler_version);
        h.write_str(&self.target_triple);
        h.write_str(&self.target_arch);
        h.write_str(&self.target_os);
        let plat_tag: u64 = match self.target_platform {
            TargetPlatform::Linux => 1,
            TargetPlatform::MacOs => 2,
            TargetPlatform::Windows => 3,
            TargetPlatform::Other => 4,
        };
        h.write_u64(plat_tag);

        let b_tag: u64 = match self.backend {
            Backend::Native => 1,
            Backend::C => 2,
            Backend::Auto => 3,
            Backend::Cranelift => 4,
            Backend::Llvm => 5,
        };
        h.write_u64(b_tag);
        h.write_u8(self.opt_level);
        h.write_bool(self.overflow_checks);

        h.write_bool(self.target.target_cpu.is_some());
        if let Some(cpu) = &self.target.target_cpu {
            h.write_str(cpu);
        }
        h.write_usize(self.target.target_features.len());
        for feat in &self.target.target_features {
            h.write_str(feat);
        }
        h.write_bool(self.target.fast_math);

        let lto_tag: u64 = match self.lto {
            LtoMode::None => 0,
            LtoMode::Thin => 1,
        };
        h.write_u64(lto_tag);

        match &self.pgo {
            PgoMode::None => {
                h.write_u64(0);
            }
            PgoMode::Generate(path) => {
                h.write_u64(1);
                h.write_str(&path.to_string_lossy());
            }
            PgoMode::Use(path) => {
                h.write_u64(2);
                h.write_str(&path.to_string_lossy());
                match std::fs::read(path) {
                    Ok(bytes) => {
                        h.write_bool(true);
                        h.write_fingerprint(fingerprint_bytes(&bytes));
                    }
                    Err(_) => {
                        h.write_bool(false);
                    }
                }
            }
        }

        let s_tag: u64 = match self.sanitizer {
            SanitizerMode::None => 0,
            SanitizerMode::Address => 1,
            SanitizerMode::Undefined => 2,
            SanitizerMode::AddressAndUndefined => 3,
            SanitizerMode::Thread => 4,
        };
        h.write_u64(s_tag);
        h.write_bool(self.test_mode);

        h.write_bool(self.linker.is_some());
        if let Some(l) = &self.linker {
            h.write_str(l);
        }

        h.write_usize(self.link_options.search_paths.len());
        for dir in &self.link_options.search_paths {
            h.write_str(&dir.to_string_lossy());
        }
        h.write_usize(self.link_options.libs.len());
        for lib in &self.link_options.libs {
            h.write_str(lib);
        }
        h.write_usize(self.link_options.extra_args.len());
        for arg in &self.link_options.extra_args {
            h.write_str(arg);
        }
    }

    pub fn fingerprint(&self) -> Fingerprint {
        let mut h = Hasher128::new();
        self.write_to_hasher(&mut h);
        h.finish()
    }
}

pub fn compute_full_bin_cache_key(
    build_cfg: &BuildConfigFingerprint,
    modules: &[(String, Fingerprint)],
) -> u64 {
    let mut h = Hasher128::new();
    h.write_str("ichor-full-bin-v3");
    build_cfg.write_to_hasher(&mut h);
    h.write_usize(modules.len());
    for (p, fp) in modules {
        h.write_str(p);
        h.write_fingerprint(*fp);
    }
    let fp = h.finish();
    fp.0 ^ fp.1
}

#[cfg_attr(
    not(all(feature = "backend-cranelift", feature = "backend-c")),
    allow(dead_code)
)]
fn compute_specialization_object_key(
    build_cfg: &BuildConfigFingerprint,
    spec_fn_name: &str,
    project_sig_fp: Fingerprint,
    hybrid_c_active: bool,
) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_str("ichor-spec-obj-v4");
    build_cfg.write_to_hasher(&mut h);
    h.write_str(spec_fn_name);
    h.write_fingerprint(project_sig_fp);
    h.write_bool(hybrid_c_active);
    h.finish()
}

#[cfg_attr(not(feature = "backend-native"), allow(dead_code))]
fn compute_specialization_native_key(
    build_cfg: &BuildConfigFingerprint,
    spec_fn_name: &str,
    project_sig_fp: Fingerprint,
) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_str("ichor-spec-nat-v3");
    build_cfg.write_to_hasher(&mut h);
    h.write_str(spec_fn_name);
    h.write_fingerprint(project_sig_fp);
    h.finish()
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn compute_specialization_project_sig_fingerprint(
    frontend: &IncrementalFrontend,
    entry_id: ModuleId,
    topo_order: &[ModuleId],
) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_str("ichor-spec-sig-v1");
    let nr_fp = frontend
        .name_resolution_fingerprint(entry_id)
        .unwrap_or(Fingerprint::ZERO);
    h.write_fingerprint(nr_fp);
    h.write_fingerprint(frontend.project_generic_templates_fingerprint(topo_order));
    h.finish()
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn compute_module_transitive_sig_fingerprint(
    frontend: &IncrementalFrontend,
    entry_id: ModuleId,
    topo_order: &[ModuleId],
) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_str("ichor-mod-sig-v3");
    let nr_fp = frontend
        .name_resolution_fingerprint(entry_id)
        .unwrap_or(Fingerprint::ZERO);
    h.write_fingerprint(nr_fp);
    h.write_usize(topo_order.len());
    for &dep_id in topo_order {
        if let Some(p) = frontend.module_path_str(dep_id) {
            h.write_str(&p);
        }
        let sig_fp = frontend
            .module_signature_fingerprint(dep_id)
            .unwrap_or(Fingerprint::ZERO);
        h.write_fingerprint(sig_fp);
    }
    h.finish()
}

pub fn compute_module_object_key(
    build_cfg: &BuildConfigFingerprint,
    module_path: &str,
    source_fp: Fingerprint,
    module_sig_fp: Fingerprint,
    hybrid_c_active: bool,
) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_str("ichor-hybrid-obj-v5");
    build_cfg.write_to_hasher(&mut h);
    h.write_str(module_path);
    h.write_fingerprint(source_fp);
    h.write_fingerprint(module_sig_fp);
    h.write_bool(hybrid_c_active);
    h.finish()
}

pub fn compute_native_module_key(
    build_cfg: &BuildConfigFingerprint,
    module_path: &str,
    source_fp: Fingerprint,
    module_sig_fp: Fingerprint,
) -> Fingerprint {
    let mut h = Hasher128::new();
    h.write_str("ichor-native-obj-v3");
    build_cfg.write_to_hasher(&mut h);
    h.write_str(module_path);
    h.write_fingerprint(source_fp);
    h.write_fingerprint(module_sig_fp);
    h.finish()
}

fn check_incremental_module_visibility(
    frontend: &IncrementalFrontend,
    topo_order: &[ModuleId],
) -> Result<(), Vec<Diagnostic>> {
    frontend.ensure_mod_loaded_populated(topo_order);
    if !frontend.has_mod_loaded() {
        return Ok(());
    }
    let trusted_std_root = locate_trusted_std_dir();
    let mut merged_items: Vec<Item> = Vec::new();
    let mut merged_origins: Vec<ItemOrigin> = Vec::new();
    for &mid in topo_order {
        let Some(prog) = frontend.ensure_parsed_ast_for_codegen(mid) else {
            continue;
        };
        let file_path = frontend.module_path_str(mid).unwrap_or_default();
        let is_std = is_trusted_std_file(Path::new(&file_path), trusted_std_root.as_deref());
        let mod_name = frontend.mod_loaded_name(mid);
        let loaded_via_mod = mod_name.is_some();
        for item in &prog.items {
            match item {
                Item::Import(_) => {}
                Item::Mod(m) => {
                    if let Some(inline_items) = &m.items {
                        for inline in inline_items {
                            merged_items.push(inline.clone());
                            merged_origins.push(ItemOrigin {
                                file_path: file_path.clone(),
                                is_std,
                                loaded_via_mod,
                                mod_name: mod_name.clone(),
                            });
                        }
                    }
                }
                other => {
                    merged_items.push(other.clone());
                    merged_origins.push(ItemOrigin {
                        file_path: file_path.clone(),
                        is_std,
                        loaded_via_mod,
                        mod_name: mod_name.clone(),
                    });
                }
            }
        }
    }
    let ast = Program {
        items: merged_items,
    };
    check_module_visibility(&ast, &merged_origins)
}

fn check_incremental_capabilities(
    frontend: &IncrementalFrontend,
    topo_order: &[ModuleId],
    std_paths: &HashSet<PathBuf>,
    graph: &PackageGraph,
) -> Result<(), Vec<Diagnostic>> {
    let mut diags = ichor_manifest::check_manifest_capability_grants(graph);
    let mut extern_fn_names: HashSet<String> = HashSet::new();
    let trusted_std_root = locate_trusted_std_dir();

    enum CapModuleSource {
        Summary(Box<ichor_query::CachedModuleSignature>),
        MissingFallback(Option<std::sync::Arc<Program>>),
    }

    let mut module_entries: Vec<(String, bool, CapModuleSource)> =
        Vec::with_capacity(topo_order.len());

    for &mid in topo_order {
        let mod_path_str = frontend
            .module_path_str(mid)
            .unwrap_or_else(|| "<unknown>".to_string());
        let mod_path = Path::new(&mod_path_str);
        let is_std = std_paths.contains(mod_path)
            || std::fs::canonicalize(mod_path)
                .map(|canon| std_paths.contains(&canon))
                .unwrap_or(false)
            || is_trusted_std_file(mod_path, trusted_std_root.as_deref());

        if let Some(sig) = frontend.module_signature(mid) {
            for ef in &sig.extern_fns {
                extern_fn_names.insert(ef.name.clone());
            }
            module_entries.push((
                mod_path_str,
                is_std,
                CapModuleSource::Summary(Box::new(sig)),
            ));
        } else {
            // Fail closed: if a module's cached capability summary is missing, fall back
            // to AST inspection under default-deny (`CapabilitySet::deny_all()`).
            let ast = frontend.ensure_parsed_ast_for_codegen(mid);
            if let Some(ref prog) = ast {
                for item in &prog.items {
                    if let Item::ExternFn(ef) = item {
                        extern_fn_names.insert(ef.name.clone());
                    }
                }
            }
            module_entries.push((mod_path_str, is_std, CapModuleSource::MissingFallback(ast)));
        }
    }

    let mut std_fn_edges: Vec<(&str, &[String])> = Vec::new();
    let mut fallback_std_asts: Vec<&Program> = Vec::new();
    for (_, is_std, src) in &module_entries {
        if !*is_std {
            continue;
        }
        match src {
            CapModuleSource::Summary(sig) => {
                for (fn_name, callees) in &sig.cap_summary.fn_call_edges {
                    std_fn_edges.push((fn_name.as_str(), callees.as_slice()));
                }
            }
            CapModuleSource::MissingFallback(Some(ast)) => {
                fallback_std_asts.push(ast.as_ref());
            }
            CapModuleSource::MissingFallback(None) => {}
        }
    }

    let mut std_fn_caps = ichor_manifest::build_std_capability_summary_from_edges(std_fn_edges);
    if !fallback_std_asts.is_empty() {
        let extra = ichor_manifest::build_std_capability_summary(
            fallback_std_asts
                .iter()
                .flat_map(|ast| ast.items.iter().map(|item| (item, true))),
        );
        for (k, v) in extra {
            std_fn_caps.entry(k).or_default().extend(v);
        }
    }

    for (mod_path_str, is_std, src) in &module_entries {
        if *is_std {
            continue;
        }
        let mod_path = Path::new(mod_path_str);
        match src {
            CapModuleSource::Summary(sig) => {
                let extern_decls: Vec<(String, Span)> = sig
                    .extern_fns
                    .iter()
                    .map(|ef| (ef.name.clone(), ef.span))
                    .collect();
                if let Some(pkg) = graph.owner_of_file(mod_path) {
                    ichor_manifest::check_module_capability_summary(
                        &extern_decls,
                        &sig.cap_summary.unsafe_uses,
                        &sig.cap_summary.call_sites,
                        pkg,
                        mod_path_str,
                        &extern_fn_names,
                        &std_fn_caps,
                        &mut diags,
                    );
                } else {
                    // Fail closed: any non-std file with no registered owner in PackageGraph
                    // is checked under default-deny restrictions (`CapabilitySet::deny_all()`).
                    let unowned = ResolvedPackage::unowned_default_deny(mod_path);
                    ichor_manifest::check_module_capability_summary(
                        &extern_decls,
                        &sig.cap_summary.unsafe_uses,
                        &sig.cap_summary.call_sites,
                        &unowned,
                        mod_path_str,
                        &extern_fn_names,
                        &std_fn_caps,
                        &mut diags,
                    );
                }
            }
            CapModuleSource::MissingFallback(Some(ast)) => {
                let unowned = ResolvedPackage::unowned_default_deny(mod_path);
                for item in &ast.items {
                    ichor_manifest::check_item_capabilities_with_summary(
                        item,
                        &unowned,
                        mod_path_str,
                        &extern_fn_names,
                        &std_fn_caps,
                        &mut diags,
                    );
                }
            }
            CapModuleSource::MissingFallback(None) => {
                diags.push(
                    Diagnostic::error(
                        "E0508",
                        format!(
                            "missing capability summary for module `{}` (failing closed under default-deny)",
                            mod_path_str
                        ),
                        Span::dummy(),
                    )
                    .with_file(mod_path_str),
                );
            }
        }
    }

    if diags.is_empty() {
        Ok(())
    } else {
        Err(diags)
    }
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn expr_needs_whole_program_mir_lowering(expr: &ichor_ast::Expr) -> bool {
    use ichor_ast::{EnumVariantInit, ExprKind};
    match &expr.kind {
        ExprKind::TryCatch { .. } | ExprKind::Provide { .. } | ExprKind::TryOp(_) => true,
        ExprKind::Closure { body, .. } => expr_needs_whole_program_mir_lowering(body),
        ExprKind::MethodCall { receiver, args, .. } => {
            expr_needs_whole_program_mir_lowering(receiver)
                || args.iter().any(expr_needs_whole_program_mir_lowering)
        }
        ExprKind::PathCall { args, .. } => {
            args.iter().any(expr_needs_whole_program_mir_lowering)
        }
        ExprKind::Call { args, .. }
        | ExprKind::SimdAssociatedCall { args, .. }
        | ExprKind::ArrayLit(args)
        | ExprKind::Tuple(args) => args.iter().any(expr_needs_whole_program_mir_lowering),
        ExprKind::CallExpr { callee, args } => {
            expr_needs_whole_program_mir_lowering(callee)
                || args.iter().any(expr_needs_whole_program_mir_lowering)
        }
        ExprKind::StringInterp { exprs, .. } => {
            exprs.iter().any(expr_needs_whole_program_mir_lowering)
        }
        ExprKind::StructLit { fields, .. } => fields
            .iter()
            .any(|(_, e)| expr_needs_whole_program_mir_lowering(e)),
        ExprKind::EnumVariant { fields, .. } => match fields {
            EnumVariantInit::Unit => false,
            EnumVariantInit::Tuple(es) => es.iter().any(expr_needs_whole_program_mir_lowering),
            EnumVariantInit::Struct(fs) => fs
                .iter()
                .any(|(_, e)| expr_needs_whole_program_mir_lowering(e)),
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
        | ExprKind::Await(e) => expr_needs_whole_program_mir_lowering(e),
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
            expr_needs_whole_program_mir_lowering(lhs)
                || expr_needs_whole_program_mir_lowering(rhs)
        }
        ExprKind::Match { scrutinee, arms } => {
            expr_needs_whole_program_mir_lowering(scrutinee)
                || arms.iter().any(|a| {
                    a.guard
                        .as_ref()
                        .is_some_and(expr_needs_whole_program_mir_lowering)
                        || expr_needs_whole_program_mir_lowering(&a.body)
                })
        }
        ExprKind::IfExpr {
            cond,
            then_block,
            else_branch,
        } => {
            expr_needs_whole_program_mir_lowering(cond)
                || block_needs_whole_program_mir_lowering(then_block)
                || else_branch
                    .as_deref()
                    .is_some_and(expr_needs_whole_program_mir_lowering)
        }
        ExprKind::LoopExpr(b) | ExprKind::BlockExpr(b) | ExprKind::UnsafeBlock(b) => {
            block_needs_whole_program_mir_lowering(b)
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

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn stmt_needs_whole_program_mir_lowering(stmt: &ichor_ast::Stmt) -> bool {
    use ichor_ast::StmtKind;
    match &stmt.kind {
        StmtKind::Let { init, .. } | StmtKind::LetPat { init, .. } => {
            expr_needs_whole_program_mir_lowering(init)
        }
        StmtKind::Assign { target, value } => {
            expr_needs_whole_program_mir_lowering(target)
                || expr_needs_whole_program_mir_lowering(value)
        }
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) | StmtKind::BreakVal(Some(e)) => {
            expr_needs_whole_program_mir_lowering(e)
        }
        StmtKind::If {
            cond,
            then_block,
            else_block,
        } => {
            expr_needs_whole_program_mir_lowering(cond)
                || block_needs_whole_program_mir_lowering(then_block)
                || else_block
                    .as_ref()
                    .is_some_and(block_needs_whole_program_mir_lowering)
        }
        StmtKind::While { cond, body } => {
            expr_needs_whole_program_mir_lowering(cond)
                || block_needs_whole_program_mir_lowering(body)
        }
        StmtKind::For { iter, body, .. } => {
            expr_needs_whole_program_mir_lowering(iter)
                || block_needs_whole_program_mir_lowering(body)
        }
        StmtKind::Loop { body } | StmtKind::Scope { body } => {
            block_needs_whole_program_mir_lowering(body)
        }
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::BreakVal(None)
        | StmtKind::Continue
        | StmtKind::Error => false,
    }
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn block_needs_whole_program_mir_lowering(block: &ichor_ast::Block) -> bool {
    block
        .stmts
        .iter()
        .any(stmt_needs_whole_program_mir_lowering)
        || block
            .tail_expr
            .as_deref()
            .is_some_and(expr_needs_whole_program_mir_lowering)
}

#[cfg_attr(
    not(any(
        feature = "backend-native",
        all(feature = "backend-cranelift", feature = "backend-c")
    )),
    allow(dead_code)
)]
fn module_needs_whole_program_mir_lowering(ast: &Program) -> bool {
    for item in &ast.items {
        match item {
            Item::Effect(_) => return true,
            Item::Function(f)
                if !f.fails.is_empty()
                    || !f.needs.is_empty()
                    || block_needs_whole_program_mir_lowering(&f.body) =>
            {
                return true;
            }
            Item::Impl(imp) => {
                for m in &imp.methods {
                    if !m.fails.is_empty()
                        || !m.needs.is_empty()
                        || block_needs_whole_program_mir_lowering(&m.body)
                    {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
fn is_aggregate_abi_type(ty: &ichor_typeck::Type) -> bool {
    matches!(
        ty,
        ichor_typeck::Type::Struct(_)
            | ichor_typeck::Type::Enum(_)
            | ichor_typeck::Type::Array { .. }
            | ichor_typeck::Type::Simd { .. }
            | ichor_typeck::Type::Tuple(_)
            | ichor_typeck::Type::Str
    )
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
fn module_has_aggregate_abi_boundary(
    mir: &ichor_mir::MirProgram,
    external_fns: &[ExternalFnSig],
) -> bool {
    let mut called_names: HashSet<&str> = HashSet::new();
    for func in &mir.functions {
        if is_aggregate_abi_type(&func.return_type) {
            return true;
        }
        for &pid in &func.params {
            if is_aggregate_abi_type(&func.locals[pid].ty) {
                return true;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let ichor_mir::MirStmt::Call { callee, .. } = stmt {
                    called_names.insert(callee.as_str());
                }
            }
        }
    }
    for ext in external_fns {
        if called_names.contains(ext.name.as_str())
            && (is_aggregate_abi_type(&ext.return_type)
                || ext.params.iter().any(is_aggregate_abi_type))
        {
            return true;
        }
    }
    false
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
struct CompiledModuleObject {
    lowered: Option<Arc<LoweredModuleCodegen>>,
    used_c_object: bool,
    has_aggregate_abi_boundary: bool,
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
enum ModuleObjectCompileResult {
    Compiled(CompiledModuleObject),
    NeedsWholeProgram,
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
struct DirtyModuleCompileOutcome {
    lowered_map: HashMap<ModuleId, Arc<LoweredModuleCodegen>>,
    /// Per-module `(used_c_object, has_aggregate_abi_boundary)` recorded during compilation.
    compiled_meta: HashMap<ModuleId, (bool, bool)>,
    /// True if any compiled module in this batch used C object codegen.
    any_used_c: bool,
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
fn external_fn_sigs_from_typed(typed: &ichor_typeck::TypedProgram) -> Vec<ExternalFnSig> {
    typed
        .functions
        .values()
        .map(|sig| ExternalFnSig {
            name: sig.name.clone(),
            params: sig.params.iter().map(|(_, _, ty)| ty.clone()).collect(),
            return_type: sig.return_type.clone(),
        })
        .collect()
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
#[allow(clippy::too_many_arguments)]
fn compile_single_module_object(
    frontend: &IncrementalFrontend,
    topo_order: &[ModuleId],
    mid: ModuleId,
    obj_path: &Path,
    reuse_cranelift_obj: Option<&Path>,
    typed_skeleton: &ichor_typeck::TypedProgram,
    external_fns: &[ExternalFnSig],
    opt_level: u8,
    overflow_checks: bool,
    target: &TargetConfig,
    hybrid_c_active: bool,
    mir_us: &AtomicU64,
    codegen_us: &AtomicU64,
) -> Result<ModuleObjectCompileResult, Diagnostic> {
    let Some(ast) = frontend.ensure_parsed_ast_for_codegen(mid) else {
        return Ok(ModuleObjectCompileResult::NeedsWholeProgram);
    };
    if module_needs_whole_program_mir_lowering(&ast) {
        return Ok(ModuleObjectCompileResult::NeedsWholeProgram);
    }

    let needs_lower =
        frontend.module_needs_lowering(mid) || ichor_typeck::program_needs_lowering(&ast);

    let (mir, lowered_opt, owned_ext_fns) = if needs_lower {
        let Some(lowered) = frontend.lower_module_for_codegen(mid, topo_order) else {
            return Ok(ModuleObjectCompileResult::NeedsWholeProgram);
        };
        let t_mir = Instant::now();
        let mut mir = ichor_mir::lower_program(&lowered.module_program, &lowered.typed);
        ichor_mir::optimize_mir_with_config(
            &mut mir,
            ichor_mir::MirOptConfig {
                opt_level,
                overflow_checks,
            },
        );
        mir_us.fetch_add(t_mir.elapsed().as_micros() as u64, Ordering::Relaxed);
        let ext = external_fn_sigs_from_typed(&lowered.typed);
        (mir, Some(lowered), Some(ext))
    } else {
        let expr_types = frontend.collect_module_expr_types(mid, typed_skeleton);
        let mut mod_statics = typed_skeleton.statics.clone();
        frontend.populate_module_static_inits(mid, topo_order, &mut mod_statics);
        let mod_typed = ichor_typeck::TypedProgram {
            structs: typed_skeleton.structs.clone(),
            enums: typed_skeleton.enums.clone(),
            functions: typed_skeleton.functions.clone(),
            statics: mod_statics,
            trait_impls: typed_skeleton.trait_impls.clone(),
            expr_types,
            pattern_binding_types: typed_skeleton.pattern_binding_types.clone(),
            method_resolutions: typed_skeleton.method_resolutions.clone(),
            method_receiver_modes: typed_skeleton.method_receiver_modes.clone(),
            warnings: Vec::new(),
            lowered_program: None,
            effects: typed_skeleton.effects.clone(),
            effect_impls: typed_skeleton.effect_impls.clone(),
            fn_needs: typed_skeleton.fn_needs.clone(),
            fn_fails: typed_skeleton.fn_fails.clone(),
            fails_result_enums: typed_skeleton.fails_result_enums.clone(),
            try_catch_err_types: typed_skeleton.try_catch_err_types.clone(),
        };

        let t_mir = Instant::now();
        let mut mir = ichor_mir::lower_program(&ast, &mod_typed);
        ichor_mir::optimize_mir_with_config(
            &mut mir,
            ichor_mir::MirOptConfig {
                opt_level,
                overflow_checks,
            },
        );
        mir_us.fetch_add(t_mir.elapsed().as_micros() as u64, Ordering::Relaxed);
        (mir, None, None)
    };

    let ext_ref: &[ExternalFnSig] = owned_ext_fns.as_deref().unwrap_or(external_fns);
    let has_aggregate_abi_boundary = module_has_aggregate_abi_boundary(&mir, ext_ref);
    let use_c_object = frontend.module_uses_normative(mid)
        || mir_uses_c_runtime_intrinsics(&mir)
        || !cranelift_supports_mir(&mir)
        || (hybrid_c_active && has_aggregate_abi_boundary);

    if !use_c_object {
        if let Some(existing_cranelift) = reuse_cranelift_obj {
            if link_or_copy_binary(existing_cranelift, obj_path).is_ok() {
                return Ok(ModuleObjectCompileResult::Compiled(CompiledModuleObject {
                    lowered: lowered_opt,
                    used_c_object: false,
                    has_aggregate_abi_boundary,
                }));
            }
        }
    }

    let t_cg = Instant::now();
    let obj_bytes = if use_c_object {
        compile_module_to_object_via_c(&mir, ext_ref, opt_level, overflow_checks, target)?
    } else {
        compile_module_to_object(&mir, ext_ref, opt_level, overflow_checks)?
    };
    write_file_atomic(obj_path, &obj_bytes).map_err(|e| {
        Diagnostic::error(
            "E0433",
            format!("failed to write cached object file: {}", e),
            Span::dummy(),
        )
    })?;
    codegen_us.fetch_add(t_cg.elapsed().as_micros() as u64, Ordering::Relaxed);

    Ok(ModuleObjectCompileResult::Compiled(CompiledModuleObject {
        lowered: lowered_opt,
        used_c_object: use_c_object,
        has_aggregate_abi_boundary,
    }))
}

#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
#[allow(clippy::too_many_arguments)]
fn compile_dirty_module_objects(
    frontend: &IncrementalFrontend,
    topo_order: &[ModuleId],
    dirty: &[(ModuleId, PathBuf, Option<PathBuf>)],
    typed_skeleton: &ichor_typeck::TypedProgram,
    external_fns: &[ExternalFnSig],
    opt_level: u8,
    overflow_checks: bool,
    target: &TargetConfig,
    hybrid_c_active: bool,
    mir_us: &AtomicU64,
    codegen_us: &AtomicU64,
) -> Result<Option<DirtyModuleCompileOutcome>, Vec<Diagnostic>> {
    if dirty.is_empty() {
        return Ok(Some(DirtyModuleCompileOutcome {
            lowered_map: HashMap::new(),
            compiled_meta: HashMap::new(),
            any_used_c: false,
        }));
    }
    if dirty.len() == 1 {
        let (mid, ref obj_path, ref reuse_cranelift) = dirty[0];
        return match compile_single_module_object(
            frontend,
            topo_order,
            mid,
            obj_path,
            reuse_cranelift.as_deref(),
            typed_skeleton,
            external_fns,
            opt_level,
            overflow_checks,
            target,
            hybrid_c_active,
            mir_us,
            codegen_us,
        )
        .map_err(|d| vec![d])?
        {
            ModuleObjectCompileResult::Compiled(compiled) => {
                let mut lowered_map = HashMap::new();
                if let Some(cg) = compiled.lowered {
                    lowered_map.insert(mid, cg);
                }
                let mut compiled_meta = HashMap::with_capacity(1);
                compiled_meta.insert(
                    mid,
                    (compiled.used_c_object, compiled.has_aggregate_abi_boundary),
                );
                Ok(Some(DirtyModuleCompileOutcome {
                    lowered_map,
                    compiled_meta,
                    any_used_c: compiled.used_c_object,
                }))
            }
            ModuleObjectCompileResult::NeedsWholeProgram => Ok(None),
        };
    }

    let num_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(dirty.len());
    let chunk_size = dirty.len().div_ceil(num_threads);

    let results: Vec<(ModuleId, Result<ModuleObjectCompileResult, Diagnostic>)> =
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in dirty.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut chunk_res = Vec::with_capacity(chunk.len());
                    for (mid, obj_path, reuse_cranelift) in chunk {
                        chunk_res.push((
                            *mid,
                            compile_single_module_object(
                                frontend,
                                topo_order,
                                *mid,
                                obj_path,
                                reuse_cranelift.as_deref(),
                                typed_skeleton,
                                external_fns,
                                opt_level,
                                overflow_checks,
                                target,
                                hybrid_c_active,
                                mir_us,
                                codegen_us,
                            ),
                        ));
                    }
                    chunk_res
                }));
            }
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });

    let mut lowered_map = HashMap::new();
    let mut compiled_meta = HashMap::with_capacity(dirty.len());
    let mut any_used_c = false;
    let mut all_supported = true;
    for (mid, r) in results {
        match r {
            Ok(ModuleObjectCompileResult::Compiled(compiled)) => {
                if let Some(cg) = compiled.lowered {
                    lowered_map.insert(mid, cg);
                }
                any_used_c |= compiled.used_c_object;
                compiled_meta.insert(
                    mid,
                    (compiled.used_c_object, compiled.has_aggregate_abi_boundary),
                );
            }
            Ok(ModuleObjectCompileResult::NeedsWholeProgram) => all_supported = false,
            Err(d) => return Err(vec![d]),
        }
    }
    if all_supported {
        Ok(Some(DirtyModuleCompileOutcome {
            lowered_map,
            compiled_meta,
            any_used_c,
        }))
    } else {
        Ok(None)
    }
}

#[cfg(feature = "backend-native")]
#[derive(Debug)]
enum NativeModuleCompileResult {
    Compiled(NativeModuleArtifact, Option<Arc<LoweredModuleCodegen>>),
    UnsupportedByNative,
    NeedsWholeProgram,
}

#[cfg(feature = "backend-native")]
#[allow(clippy::too_many_arguments)]
fn compile_single_module_native(
    frontend: &IncrementalFrontend,
    topo_order: &[ModuleId],
    mid: ModuleId,
    art_path: &Path,
    typed_skeleton: &ichor_typeck::TypedProgram,
    overflow_checks: bool,
    mir_us: &AtomicU64,
    codegen_us: &AtomicU64,
) -> Result<NativeModuleCompileResult, Diagnostic> {
    let Some(ast) = frontend.ensure_parsed_ast_for_codegen(mid) else {
        return Ok(NativeModuleCompileResult::NeedsWholeProgram);
    };
    if module_needs_whole_program_mir_lowering(&ast) {
        return Ok(NativeModuleCompileResult::NeedsWholeProgram);
    }

    let needs_lower =
        frontend.module_needs_lowering(mid) || ichor_typeck::program_needs_lowering(&ast);

    let (mir, lowered_opt) = if needs_lower {
        let Some(lowered) = frontend.lower_module_for_codegen(mid, topo_order) else {
            return Ok(NativeModuleCompileResult::NeedsWholeProgram);
        };
        let t_mir = Instant::now();
        let mir = ichor_mir::lower_program(&lowered.module_program, &lowered.typed);
        mir_us.fetch_add(t_mir.elapsed().as_micros() as u64, Ordering::Relaxed);
        (mir, Some(lowered))
    } else {
        let expr_types = frontend.collect_module_expr_types(mid, typed_skeleton);
        let mut mod_statics = typed_skeleton.statics.clone();
        frontend.populate_module_static_inits(mid, topo_order, &mut mod_statics);
        let mod_typed = ichor_typeck::TypedProgram {
            structs: typed_skeleton.structs.clone(),
            enums: typed_skeleton.enums.clone(),
            functions: typed_skeleton.functions.clone(),
            statics: mod_statics,
            trait_impls: typed_skeleton.trait_impls.clone(),
            expr_types,
            pattern_binding_types: typed_skeleton.pattern_binding_types.clone(),
            method_resolutions: typed_skeleton.method_resolutions.clone(),
            method_receiver_modes: typed_skeleton.method_receiver_modes.clone(),
            warnings: Vec::new(),
            lowered_program: None,
            effects: typed_skeleton.effects.clone(),
            effect_impls: typed_skeleton.effect_impls.clone(),
            fn_needs: typed_skeleton.fn_needs.clone(),
            fn_fails: typed_skeleton.fn_fails.clone(),
            fails_result_enums: typed_skeleton.fails_result_enums.clone(),
            try_catch_err_types: typed_skeleton.try_catch_err_types.clone(),
        };

        let t_mir = Instant::now();
        let mir = ichor_mir::lower_program(&ast, &mod_typed);
        mir_us.fetch_add(t_mir.elapsed().as_micros() as u64, Ordering::Relaxed);
        (mir, None)
    };

    if mir_uses_c_runtime_intrinsics(&mir) || !native_supports_mir(&mir) {
        return Ok(NativeModuleCompileResult::UnsupportedByNative);
    }

    let t_cg = Instant::now();
    let artifact = compile_module_artifact(&mir, overflow_checks)?;
    let bytes = artifact.to_bytes();
    write_file_atomic(art_path, &bytes).map_err(|e| {
        Diagnostic::error(
            "E0413",
            format!("failed to write cached native module artifact: {}", e),
            Span::dummy(),
        )
    })?;
    codegen_us.fetch_add(t_cg.elapsed().as_micros() as u64, Ordering::Relaxed);

    Ok(NativeModuleCompileResult::Compiled(artifact, lowered_opt))
}

#[derive(Debug)]
#[cfg(feature = "backend-native")]
enum NativeBatchOutcome {
    Ready(
        Vec<(usize, NativeModuleArtifact)>,
        HashMap<ModuleId, Arc<LoweredModuleCodegen>>,
    ),
    UnsupportedByNative,
    NeedsWholeProgram,
}

#[cfg(feature = "backend-native")]
#[allow(clippy::too_many_arguments)]
fn compile_dirty_module_native_artifacts(
    frontend: &IncrementalFrontend,
    topo_order: &[ModuleId],
    dirty: &[(usize, ModuleId, PathBuf)],
    typed_skeleton: &ichor_typeck::TypedProgram,
    overflow_checks: bool,
    mir_us: &AtomicU64,
    codegen_us: &AtomicU64,
) -> Result<NativeBatchOutcome, Vec<Diagnostic>> {
    if dirty.is_empty() {
        return Ok(NativeBatchOutcome::Ready(Vec::new(), HashMap::new()));
    }
    if dirty.len() == 1 {
        let (slot, mid, ref art_path) = dirty[0];
        return match compile_single_module_native(
            frontend,
            topo_order,
            mid,
            art_path,
            typed_skeleton,
            overflow_checks,
            mir_us,
            codegen_us,
        )
        .map_err(|d| vec![d])?
        {
            NativeModuleCompileResult::Compiled(art, lowered_opt) => {
                let mut map = HashMap::new();
                if let Some(cg) = lowered_opt {
                    map.insert(mid, cg);
                }
                Ok(NativeBatchOutcome::Ready(vec![(slot, art)], map))
            }
            NativeModuleCompileResult::UnsupportedByNative => {
                Ok(NativeBatchOutcome::UnsupportedByNative)
            }
            NativeModuleCompileResult::NeedsWholeProgram => {
                Ok(NativeBatchOutcome::NeedsWholeProgram)
            }
        };
    }

    let num_threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .min(dirty.len());
    let chunk_size = dirty.len().div_ceil(num_threads);

    let results: Vec<(usize, ModuleId, Result<NativeModuleCompileResult, Diagnostic>)> =
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in dirty.chunks(chunk_size) {
                handles.push(scope.spawn(move || {
                    let mut chunk_res = Vec::with_capacity(chunk.len());
                    for (slot, mid, art_path) in chunk {
                        chunk_res.push((
                            *slot,
                            *mid,
                            compile_single_module_native(
                                frontend,
                                topo_order,
                                *mid,
                                art_path,
                                typed_skeleton,
                                overflow_checks,
                                mir_us,
                                codegen_us,
                            ),
                        ));
                    }
                    chunk_res
                }));
            }
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });

    let mut compiled = Vec::with_capacity(dirty.len());
    let mut lowered_map = HashMap::new();
    let mut unsupported_by_native = false;
    let mut needs_whole_program = false;
    for (slot, mid, r) in results {
        match r {
            Ok(NativeModuleCompileResult::Compiled(art, lowered_opt)) => {
                compiled.push((slot, art));
                if let Some(cg) = lowered_opt {
                    lowered_map.insert(mid, cg);
                }
            }
            Ok(NativeModuleCompileResult::UnsupportedByNative) => unsupported_by_native = true,
            Ok(NativeModuleCompileResult::NeedsWholeProgram) => needs_whole_program = true,
            Err(d) => return Err(vec![d]),
        }
    }
    if needs_whole_program {
        return Ok(NativeBatchOutcome::NeedsWholeProgram);
    }
    if unsupported_by_native {
        return Ok(NativeBatchOutcome::UnsupportedByNative);
    }
    Ok(NativeBatchOutcome::Ready(compiled, lowered_map))
}

#[cfg(feature = "backend-native")]
enum IncrementalNativeAttempt {
    Compiled(Box<CompileResult>),
    FallbackToCranelift,
    FallbackToWholeProgram,
}

#[cfg(feature = "backend-native")]
#[allow(clippy::too_many_arguments)]
fn try_compile_incremental_native_with_frontend(
    frontend: &IncrementalFrontend,
    check_out: &ichor_query::FrontendCheckOutput,
    cache_dir: &Path,
    out_path: &Path,
    cached_bin: &Path,
    build_cfg: &BuildConfigFingerprint,
    overflow_checks: bool,
    total_start: Instant,
) -> Result<IncrementalNativeAttempt, Vec<Diagnostic>> {
    let native_dir = cache_dir.join("native-objects");
    let _ = std::fs::create_dir_all(&native_dir);

    let mod_count = check_out.topo_order.len();
    let mut all_modules: Vec<(usize, ModuleId, PathBuf)> = Vec::with_capacity(mod_count);
    let mut dirty_modules: Vec<(usize, ModuleId, PathBuf)> = Vec::new();
    let mut cached_art_paths: Vec<PathBuf> = Vec::new();
    let mut artifacts: Vec<Option<NativeModuleArtifact>> = vec![None; mod_count];
    let module_sig_fp =
        compute_module_transitive_sig_fingerprint(frontend, check_out.entry_id, &check_out.topo_order);

    for (slot, &mid) in check_out.topo_order.iter().enumerate() {
        let mod_path = frontend.module_path_str(mid).unwrap_or_default();
        let src_fp = frontend
            .module_source_fingerprint(mid)
            .unwrap_or(Fingerprint::ZERO);
        let art_key = compute_native_module_key(build_cfg, &mod_path, src_fp, module_sig_fp);
        let art_path = native_dir.join(format!("{:016x}{:016x}.nat", art_key.0, art_key.1));
        if let Ok(mut file) = std::fs::File::open(&art_path) {
            use std::io::Read;
            if let Ok(meta) = file.metadata() {
                let len = meta.len() as usize;
                let mut bytes = vec![0u8; len];
                if file.read_exact(&mut bytes).is_ok() {
                    if let Ok(art) = NativeModuleArtifact::from_bytes(&bytes) {
                        touch_open_cache_file_with_meta_if_stale(&file, &meta, &art_path);
                        artifacts[slot] = Some(art);
                        cached_art_paths.push(art_path.clone());
                        all_modules.push((slot, mid, art_path));
                        continue;
                    }
                }
            }
            // Corrupted or truncated cached blob: remove and recompile transparently.
            drop(file);
            let _ = std::fs::remove_file(&art_path);
        }
        dirty_modules.push((slot, mid, art_path.clone()));
        all_modules.push((slot, mid, art_path));
    }

    let mut modules_cached = cached_art_paths.len();
    let mut modules_recompiled = dirty_modules.len();

    let mir_us = AtomicU64::new(0);
    let codegen_us = AtomicU64::new(0);

    let mut fallback_typed_skeleton: Option<ichor_typeck::TypedProgram> = None;
    let mut lowered_by_mod: HashMap<ModuleId, Arc<LoweredModuleCodegen>> = HashMap::new();

    if !dirty_modules.is_empty() {
        let symbols_cover_dirty = check_out.resolved_symbols.is_some()
            && dirty_modules
                .iter()
                .all(|(_, mid, _)| check_out.resolved_symbols_modules.contains(mid));
        let typed_skeleton: &ichor_typeck::TypedProgram = if symbols_cover_dirty {
            &check_out.resolved_symbols.as_ref().unwrap().typed
        } else {
            fallback_typed_skeleton = Some(frontend.build_resolved_symbols(&check_out.topo_order));
            fallback_typed_skeleton.as_ref().unwrap()
        };
        match compile_dirty_module_native_artifacts(
            frontend,
            &check_out.topo_order,
            &dirty_modules,
            typed_skeleton,
            overflow_checks,
            &mir_us,
            &codegen_us,
        )? {
            NativeBatchOutcome::Ready(compiled, lowered_map) => {
                for (slot, art) in compiled {
                    artifacts[slot] = Some(art);
                }
                lowered_by_mod.extend(lowered_map);
            }
            NativeBatchOutcome::UnsupportedByNative => {
                return Ok(IncrementalNativeAttempt::FallbackToCranelift);
            }
            NativeBatchOutcome::NeedsWholeProgram => {
                return Ok(IncrementalNativeAttempt::FallbackToWholeProgram);
            }
        }
    }

    // Deduplicate and load/compile cached native specialization artifacts (`native-objects/spec_*.nat`)
    let mut spec_owners: BTreeMap<String, ModuleId> = BTreeMap::new();
    for &mid in &check_out.topo_order {
        for spec_name in frontend.module_spec_deps(mid) {
            spec_owners.entry(spec_name).or_insert(mid);
        }
    }
    let spec_sig_fp = if spec_owners.is_empty() {
        Fingerprint::ZERO
    } else {
        compute_specialization_project_sig_fingerprint(
            frontend,
            check_out.entry_id,
            &check_out.topo_order,
        )
    };
    let mut spec_artifacts: Vec<NativeModuleArtifact> = Vec::with_capacity(spec_owners.len());
    let mut spec_art_paths: Vec<PathBuf> = Vec::with_capacity(spec_owners.len());

    for (spec_fn_name, owner_mid) in &spec_owners {
        let spec_key = compute_specialization_native_key(build_cfg, spec_fn_name, spec_sig_fp);
        let spec_path = native_dir.join(format!("spec_{:016x}{:016x}.nat", spec_key.0, spec_key.1));
        if let Ok(bytes) = std::fs::read(&spec_path) {
            if let Ok(art) = NativeModuleArtifact::from_bytes(&bytes) {
                touch_cache_file(&spec_path);
                spec_artifacts.push(art);
                spec_art_paths.push(spec_path);
                continue;
            }
            let _ = std::fs::remove_file(&spec_path);
        }
        let cg = match lowered_by_mod.get(owner_mid).cloned() {
            Some(c) => c,
            None => match frontend.lower_module_for_codegen(*owner_mid, &check_out.topo_order) {
                Some(c) => {
                    lowered_by_mod.insert(*owner_mid, Arc::clone(&c));
                    c
                }
                None => return Ok(IncrementalNativeAttempt::FallbackToWholeProgram),
            },
        };
        let Some(spec_fn) = cg.specializations.iter().find_map(|item| match item {
            Item::Function(f) if f.name == *spec_fn_name => Some(f),
            _ => None,
        }) else {
            return Ok(IncrementalNativeAttempt::FallbackToCranelift);
        };
        let mut spec_typed = cg.typed.clone();
        spec_typed.expr_types = cg
            .spec_expr_types
            .get(spec_fn_name)
            .cloned()
            .unwrap_or_default();
        spec_typed.pattern_binding_types = cg
            .spec_pattern_binding_types
            .get(spec_fn_name)
            .cloned()
            .unwrap_or_default();
        spec_typed.method_resolutions = cg
            .spec_method_resolutions
            .get(spec_fn_name)
            .cloned()
            .unwrap_or_default();
        let spec_prog = Program {
            items: vec![Item::Function(spec_fn.clone())],
        };
        let t_mir = Instant::now();
        let spec_mir = ichor_mir::lower_program(&spec_prog, &spec_typed);
        mir_us.fetch_add(t_mir.elapsed().as_micros() as u64, Ordering::Relaxed);
        if mir_uses_c_runtime_intrinsics(&spec_mir) || !native_supports_mir(&spec_mir) {
            return Ok(IncrementalNativeAttempt::FallbackToCranelift);
        }
        let t_cg = Instant::now();
        let art = compile_module_artifact(&spec_mir, overflow_checks).map_err(|d| vec![d])?;
        let bytes = art.to_bytes();
        write_file_atomic(&spec_path, &bytes).map_err(|e| {
            vec![Diagnostic::error(
                "E0413",
                format!("failed to write cached native specialization artifact: {}", e),
                Span::dummy(),
            )]
        })?;
        codegen_us.fetch_add(t_cg.elapsed().as_micros() as u64, Ordering::Relaxed);
        spec_artifacts.push(art);
        spec_art_paths.push(spec_path);
    }

    let mut final_artifacts: Vec<NativeModuleArtifact> = artifacts
        .into_iter()
        .map(|opt| opt.expect("every module slot populated"))
        .collect();
    final_artifacts.extend(spec_artifacts);

    let t_link = Instant::now();
    match link_module_artifacts_to_file(&final_artifacts, out_path) {
        Ok(()) => {
            codegen_us.fetch_add(t_link.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        Err(first_err) if modules_cached > 0 => {
            // Safe recovery if a cached native blob was somehow inconsistent:
            // invalidate cached blobs, recompile all modules cleanly, and retry linking once.
            for p in &cached_art_paths {
                let _ = std::fs::remove_file(p);
            }
            let symbols_cover_all = check_out.resolved_symbols.is_some()
                && check_out.resolved_symbols_modules.len() == check_out.topo_order.len();
            let typed_skeleton: &ichor_typeck::TypedProgram = if symbols_cover_all {
                &check_out.resolved_symbols.as_ref().unwrap().typed
            } else {
                fallback_typed_skeleton
                    .get_or_insert_with(|| frontend.build_resolved_symbols(&check_out.topo_order))
            };
            let mut rebuilt: Vec<Option<NativeModuleArtifact>> = vec![None; mod_count];
            match compile_dirty_module_native_artifacts(
                frontend,
                &check_out.topo_order,
                &all_modules,
                typed_skeleton,
                overflow_checks,
                &mir_us,
                &codegen_us,
            )? {
                NativeBatchOutcome::Ready(compiled, _) => {
                    for (slot, art) in compiled {
                        rebuilt[slot] = Some(art);
                    }
                }
                NativeBatchOutcome::UnsupportedByNative => {
                    return Ok(IncrementalNativeAttempt::FallbackToCranelift);
                }
                NativeBatchOutcome::NeedsWholeProgram => {
                    return Ok(IncrementalNativeAttempt::FallbackToWholeProgram);
                }
            }
            let mut rebuilt_artifacts: Vec<NativeModuleArtifact> = rebuilt
                .into_iter()
                .map(|opt| opt.expect("every module slot populated"))
                .collect();
            for p in &spec_art_paths {
                if let Ok(bytes) = std::fs::read(p) {
                    if let Ok(art) = NativeModuleArtifact::from_bytes(&bytes) {
                        rebuilt_artifacts.push(art);
                    }
                }
            }
            modules_cached = 0;
            modules_recompiled = all_modules.len();
            let t_retry = Instant::now();
            link_module_artifacts_to_file(&rebuilt_artifacts, out_path)
                .map_err(|_| vec![first_err])?;
            codegen_us.fetch_add(t_retry.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        Err(e) => return Err(vec![e]),
    }

    // Persist full-binary cache via hard_link (fallback to copy) and save dirty query shards
    if std::fs::create_dir_all(cache_dir).is_ok() {
        let wrote_bin = link_or_copy_binary(out_path, cached_bin).is_ok();
        let _ = frontend.save_to_dir(cache_dir);
        let mut protected: Vec<PathBuf> =
            Vec::with_capacity(all_modules.len() + spec_art_paths.len() + 1);
        protected.push(cached_bin.to_path_buf());
        for (_, _, p) in &all_modules {
            protected.push(p.clone());
        }
        protected.extend(spec_art_paths.iter().cloned());
        prune_cache_dir_budgeted(
            cache_dir,
            &protected,
            modules_recompiled > 0 || wrote_bin,
            frontend.current_revision().0,
        );
    }

    let timings = PhaseTimings {
        lex_us: check_out.timings.lex_us,
        parse_us: check_out.timings.parse_us,
        typeck_us: check_out.timings.typeck_us,
        borrowck_us: check_out.timings.borrowck_us,
        mir_us: mir_us.load(Ordering::Relaxed) as u128,
        codegen_us: codegen_us.load(Ordering::Relaxed) as u128,
        link_us: 0,
        linker_used: Some("native-elf64".to_string()),
        total_us: total_start.elapsed().as_micros(),
        cache_hit: false,
        modules_cached,
        modules_recompiled,
    };

    Ok(IncrementalNativeAttempt::Compiled(Box::new(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path.to_path_buf()),
        backend_used: Some(Backend::Native),
        timings,
    })))
}

#[cfg(any(
    feature = "backend-native",
    all(feature = "backend-cranelift", feature = "backend-c")
))]
enum IncrementalDevOutcome {
    Compiled(Box<CompileResult>),
    FallbackWholeProgram {
        ast: Program,
        full_bin_key: u64,
        frontend_timings: PhaseTimings,
    },
}

/// Orchestrates module-level incremental `--dev --cache` compilation backed by `ichor-query`:
/// runs the incremental frontend once, checks the full-binary cache, attempts incremental
/// `native-elf64` (in-process linking) when eligible, and falls back cleanly to incremental
/// Cranelift `.o` caching or the whole-program pipeline as needed (reusing the checked
/// frontend without re-running import discovery).
#[cfg(any(
    feature = "backend-native",
    all(feature = "backend-cranelift", feature = "backend-c")
))]
fn try_compile_incremental_dev(
    path: &Path,
    options: &CompileOptions,
    graph: Option<&PackageGraph>,
    effective_linker: Option<&str>,
    can_try_native: bool,
    can_try_cranelift: bool,
    total_start: Instant,
) -> Result<IncrementalDevOutcome, Vec<Diagnostic>> {
    let cache_dir = options.cache_dir.as_ref().expect("cache_dir checked");
    let out_path = options
        .output_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("a.out"));
    let compiler_version = active_toolchain_version().to_string();

    let frontend = IncrementalFrontend::load_or_new(cache_dir, &compiler_version);
    let query_opts = FrontendCheckOptions {
        cache_dir: Some(cache_dir.clone()),
        compiler_version: compiler_version.clone(),
        max_errors_per_file: DEFAULT_MAX_ERRORS_PER_FILE,
        parallel: true,
    };

    let std_paths = std::sync::RwLock::new(HashSet::<PathBuf>::new());
    let resolver = |cur: &Path, mod_path: &[String], span: Span| {
        let resolved = resolve_import_path(cur, mod_path, span, graph)?;
        let cur_canon = std::fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
        let parent_is_std = std_paths.read().unwrap().contains(&cur_canon);
        if parent_is_std || mod_path.first().map(|s| s.as_str()) == Some("std") {
            let target_canon =
                std::fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
            std_paths.write().unwrap().insert(target_canon);
        }
        Ok(resolved)
    };

    let check_out = frontend.check_project(path, &resolver, &query_opts);
    if let Some(g) = graph {
        let std_set = std_paths.read().unwrap();
        if let Err(cap_diags) =
            check_incremental_capabilities(&frontend, &check_out.topo_order, &std_set, g)
        {
            let _ = frontend.save_to_dir(cache_dir);
            return Err(cap_diags);
        }
    }
    if !check_out.diagnostics.is_empty() {
        let _ = frontend.save_to_dir(cache_dir);
        return Err(check_out.diagnostics);
    }
    if let Err(vis_diags) = check_incremental_module_visibility(&frontend, &check_out.topo_order) {
        let _ = frontend.save_to_dir(cache_dir);
        return Err(vis_diags);
    }

    let overflow_checks = options.overflow_checks_enabled();

    // Preserve zero-change full-binary cache fast path (hard_link with copy fallback)
    let module_fingerprints: Vec<(String, Fingerprint)> = check_out
        .topo_order
        .iter()
        .map(|&mid| {
            (
                frontend.module_path_str(mid).unwrap_or_default(),
                frontend
                    .module_source_fingerprint(mid)
                    .unwrap_or(Fingerprint::ZERO),
            )
        })
        .collect();
    let build_cfg =
        BuildConfigFingerprint::from_compile_options(&compiler_version, options, effective_linker);
    let full_bin_key = compute_full_bin_cache_key(&build_cfg, &module_fingerprints);
    let cached_bin = cache_dir.join(format!("{:016x}.bin", full_bin_key));
    if cached_bin.exists() && link_or_copy_binary(&cached_bin, &out_path).is_ok() {
        touch_cache_file(&cached_bin);
        let _ = frontend.save_to_dir(cache_dir);
        let timings = PhaseTimings {
            cache_hit: true,
            total_us: total_start.elapsed().as_micros(),
            ..Default::default()
        };
        let backend_used = if can_try_native {
            Backend::Native
        } else {
            Backend::Cranelift
        };
        return Ok(IncrementalDevOutcome::Compiled(Box::new(CompileResult {
            emitted_text: None,
            output_binary: Some(out_path),
            backend_used: Some(backend_used),
            timings,
        })));
    }

    let make_fallback = || {
        let _ = frontend.save_to_dir(cache_dir);
        let ast = frontend.build_merged_program_for_fallback(&check_out.topo_order);
        let frontend_timings = PhaseTimings {
            lex_us: check_out.timings.lex_us,
            parse_us: check_out.timings.parse_us,
            typeck_us: check_out.timings.typeck_us,
            borrowck_us: check_out.timings.borrowck_us,
            ..Default::default()
        };
        IncrementalDevOutcome::FallbackWholeProgram {
            ast,
            full_bin_key,
            frontend_timings,
        }
    };

    // Safety net: fall back cleanly to whole-program pipeline ONLY if any module declares
    // `extern` functions, `static` items, or `async fn` items, while ALWAYS persisting
    // `query-cache.bin` and reusing the already-loaded frontend ASTs.
    if frontend.has_non_cranelift_signatures(&check_out.topo_order) {
        return Ok(make_fallback());
    }

    #[cfg(feature = "backend-native")]
    if can_try_native {
        match try_compile_incremental_native_with_frontend(
            &frontend,
            &check_out,
            cache_dir,
            &out_path,
            &cached_bin,
            &build_cfg,
            overflow_checks,
            total_start,
        )? {
            IncrementalNativeAttempt::Compiled(res) => {
                return Ok(IncrementalDevOutcome::Compiled(res));
            }
            IncrementalNativeAttempt::FallbackToWholeProgram => {
                return Ok(make_fallback());
            }
            IncrementalNativeAttempt::FallbackToCranelift => {
                if !can_try_cranelift {
                    return Ok(make_fallback());
                }
            }
        }
    }

    #[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
    if can_try_cranelift {
        if let Some(res) = try_compile_incremental_cranelift(
            &frontend,
            &check_out,
            options,
            effective_linker,
            cache_dir,
            &out_path,
            &cached_bin,
            &build_cfg,
            overflow_checks,
            total_start,
        )? {
            return Ok(IncrementalDevOutcome::Compiled(Box::new(res)));
        }
    }
    #[cfg(not(all(feature = "backend-cranelift", feature = "backend-c")))]
    let _ = (can_try_cranelift, effective_linker);

    Ok(make_fallback())
}

/// Attempts module-level incremental MIR lowering and per-module Cranelift `.o` caching
/// backed by `ichor-query`. Returns `Ok(None)` to fall back cleanly to the whole-program
/// pipeline when C runtime intrinsics or unsupported MIR features require it.
#[cfg(all(feature = "backend-cranelift", feature = "backend-c"))]
#[allow(clippy::too_many_arguments)]
fn try_compile_incremental_cranelift(
    frontend: &IncrementalFrontend,
    check_out: &ichor_query::FrontendCheckOutput,
    options: &CompileOptions,
    effective_linker: Option<&str>,
    cache_dir: &Path,
    out_path: &Path,
    cached_bin: &Path,
    build_cfg: &BuildConfigFingerprint,
    overflow_checks: bool,
    total_start: Instant,
) -> Result<Option<CompileResult>, Vec<Diagnostic>> {
    // Validate linker override upfront so invalid linkers consistently fail with E0436.
    let resolved_linker = resolve_linker(effective_linker).map_err(|d| vec![d])?;
    emit_fallback_warning_once(&resolved_linker);

    let objects_dir = cache_dir.join("objects");
    let _ = std::fs::create_dir_all(&objects_dir);

    // Aggregate C runtime slice requirements from lightweight index intrinsic flags without loading green shards.
    let mut rt_slices = ichor_codegen::c_runtime_cache::RuntimeSlices {
        needs_sys: false,
        needs_sync: false,
        needs_eco: false,
        needs_rt: false,
    };
    for &mid in &check_out.topo_order {
        if let Some(flags) = frontend.module_intrinsic_flags(mid) {
            let uses_sys = (flags & ichor_query::CAP_FLAG_SYS_INTRINSICS) != 0;
            let uses_sync = (flags & ichor_query::CAP_FLAG_SYNC_INTRINSICS) != 0;
            let uses_mem = (flags & ichor_query::CAP_FLAG_MEM_INTRINSICS) != 0;
            let uses_rt_bridge = (flags & ichor_query::CAP_FLAG_RT_BRIDGE) != 0;
            let uses_eco = (flags & ichor_query::CAP_FLAG_ECO_INTRINSICS) != 0;
            rt_slices.needs_sys |= uses_sys;
            rt_slices.needs_sync |= uses_sync;
            rt_slices.needs_eco |= uses_eco;
            rt_slices.needs_rt |= uses_rt_bridge || uses_mem || uses_sys;
        } else if let Some(sig) = frontend.module_signature(mid) {
            let cs = &sig.cap_summary;
            rt_slices.needs_sys |= cs.uses_sys_intrinsics;
            rt_slices.needs_sync |= cs.uses_sync_intrinsics;
            rt_slices.needs_eco |= cs.uses_eco_intrinsics;
            rt_slices.needs_rt |= cs.uses_rt_bridge || cs.uses_mem_intrinsics || cs.uses_sys_intrinsics;
        }
    }

    // Compute initial hybrid C ABI mode upfront from all cached C-fallback signals before resolving
    // cached object keys so untouched aggregate-boundary modules never hit stale Cranelift `.o` files.
    let mut hybrid_c_active = frontend.any_module_uses_normative(&check_out.topo_order)
        || frontend.any_module_needs_lowering(&check_out.topo_order)
        || rt_slices.needs_sys
        || rt_slices.needs_sync
        || rt_slices.needs_eco
        || rt_slices.needs_rt;

    let mut module_key_inputs: Vec<(ModuleId, String, Fingerprint)> =
        Vec::with_capacity(check_out.topo_order.len());
    let mut all_modules: Vec<(ModuleId, PathBuf)> = Vec::with_capacity(check_out.topo_order.len());
    let mut dirty_modules: Vec<(ModuleId, PathBuf, Option<PathBuf>)> = Vec::new();
    let mut cached_obj_paths: Vec<PathBuf> = Vec::new();
    let module_sig_fp =
        compute_module_transitive_sig_fingerprint(frontend, check_out.entry_id, &check_out.topo_order);

    for &mid in &check_out.topo_order {
        let mod_path = frontend.module_path_str(mid).unwrap_or_default();
        let src_fp = frontend
            .module_source_fingerprint(mid)
            .unwrap_or(Fingerprint::ZERO);
        let obj_key = compute_module_object_key(
            build_cfg,
            &mod_path,
            src_fp,
            module_sig_fp,
            hybrid_c_active,
        );
        let obj_path = objects_dir.join(format!("{:016x}{:016x}.o", obj_key.0, obj_key.1));
        if is_valid_cached_object(&obj_path) {
            touch_cache_file(&obj_path);
            cached_obj_paths.push(obj_path.clone());
        } else {
            dirty_modules.push((mid, obj_path.clone(), None));
        }
        module_key_inputs.push((mid, mod_path, src_fp));
        all_modules.push((mid, obj_path));
    }

    let mut modules_cached = cached_obj_paths.len();
    let mut modules_recompiled = dirty_modules.len();

    let mir_us = AtomicU64::new(0);
    let codegen_us = AtomicU64::new(0);

    let mut fallback_typed_skeleton: Option<ichor_typeck::TypedProgram> = None;
    let mut external_fns_opt: Option<Vec<ExternalFnSig>> = None;
    let mut lowered_by_mod: HashMap<ModuleId, Arc<LoweredModuleCodegen>> = HashMap::new();

    if !dirty_modules.is_empty() {
        let symbols_cover_dirty = check_out.resolved_symbols.is_some()
            && dirty_modules
                .iter()
                .all(|(mid, _, _)| check_out.resolved_symbols_modules.contains(mid));
        let typed_skeleton: &ichor_typeck::TypedProgram = if symbols_cover_dirty {
            &check_out.resolved_symbols.as_ref().unwrap().typed
        } else {
            fallback_typed_skeleton = Some(frontend.build_resolved_symbols(&check_out.topo_order));
            fallback_typed_skeleton.as_ref().unwrap()
        };
        let external_fns = external_fn_sigs_from_typed(typed_skeleton);

        let Some(compile_outcome) = compile_dirty_module_objects(
            frontend,
            &check_out.topo_order,
            &dirty_modules,
            typed_skeleton,
            &external_fns,
            options.opt_level,
            overflow_checks,
            &options.target,
            hybrid_c_active,
            &mir_us,
            &codegen_us,
        )?
        else {
            return Ok(None);
        };
        lowered_by_mod.extend(compile_outcome.lowered_map);
        external_fns_opt = Some(external_fns);

        // If a dirty module triggered a late per-module C fallback while `hybrid_c_active` was
        // `false`, escalate the entire build to `hybrid_c_active = true`, recompute cache keys,
        // ensure no C object remains under a `hybrid_c_active = false` key, and recompile any
        // module with an aggregate ABI boundary under the uniform C ABI before linking.
        if !hybrid_c_active && compile_outcome.any_used_c {
            hybrid_c_active = true;
            let mut escalation_dirty: Vec<(ModuleId, PathBuf, Option<PathBuf>)> = Vec::new();
            let mut new_cached_obj_paths: Vec<PathBuf> = Vec::new();
            let mut reused_count: usize = 0;

            for (idx, (mid, mod_path, src_fp)) in module_key_inputs.iter().enumerate() {
                let old_obj_path = all_modules[idx].1.clone();
                let new_key = compute_module_object_key(
                    build_cfg,
                    mod_path,
                    *src_fp,
                    module_sig_fp,
                    true,
                );
                let new_obj_path =
                    objects_dir.join(format!("{:016x}{:016x}.o", new_key.0, new_key.1));
                all_modules[idx].1 = new_obj_path.clone();

                let compiled_in_pass1 = compile_outcome.compiled_meta.get(mid).copied();

                // Never leave a C-compiled object stored under a `hybrid_c_active = false` key;
                // otherwise a future incremental build starting with `hybrid_c_active = false`
                // could silently hit that C `.o` and link it against Cranelift objects.
                if let Some((true, _)) = compiled_in_pass1 {
                    if !is_valid_cached_object(&new_obj_path) {
                        let _ = link_or_copy_binary(&old_obj_path, &new_obj_path);
                    }
                    let _ = std::fs::remove_file(&old_obj_path);
                    if is_valid_cached_object(&new_obj_path) {
                        continue;
                    }
                }

                if is_valid_cached_object(&new_obj_path) {
                    touch_cache_file(&new_obj_path);
                    new_cached_obj_paths.push(new_obj_path);
                    reused_count += 1;
                    continue;
                }

                match compiled_in_pass1 {
                    Some((false, false)) => {
                        // Already compiled via Cranelift in pass 1 and has no aggregate ABI
                        // boundary, so its object under `hybrid_c_active = true` is identical.
                        if link_or_copy_binary(&old_obj_path, &new_obj_path).is_ok() {
                            continue;
                        }
                        escalation_dirty.push((*mid, new_obj_path, None));
                    }
                    Some((false, true)) => {
                        // Compiled via Cranelift in pass 1, but has an aggregate ABI boundary:
                        // must recompile via C under `hybrid_c_active = true`.
                        escalation_dirty.push((*mid, new_obj_path, None));
                    }
                    Some((true, _)) => {
                        escalation_dirty.push((*mid, new_obj_path, None));
                    }
                    None => {
                        // Untouched cache hit from pass 1 (`hybrid_c_active = false`). Recompile
                        // via C if it has an aggregate ABI boundary, or reuse `old_obj_path`
                        // directly if it does not.
                        escalation_dirty.push((*mid, new_obj_path, Some(old_obj_path)));
                    }
                }
            }

            if !escalation_dirty.is_empty() {
                let symbols_cover_escalation = check_out.resolved_symbols.is_some()
                    && escalation_dirty
                        .iter()
                        .all(|(mid, _, _)| check_out.resolved_symbols_modules.contains(mid));
                let esc_typed_skeleton: &ichor_typeck::TypedProgram = if symbols_cover_escalation {
                    &check_out.resolved_symbols.as_ref().unwrap().typed
                } else {
                    fallback_typed_skeleton.get_or_insert_with(|| {
                        frontend.build_resolved_symbols(&check_out.topo_order)
                    })
                };
                let esc_external_fns = if symbols_cover_escalation {
                    external_fns_opt
                        .get_or_insert_with(|| external_fn_sigs_from_typed(esc_typed_skeleton))
                } else {
                    external_fns_opt = Some(external_fn_sigs_from_typed(esc_typed_skeleton));
                    external_fns_opt.as_ref().unwrap()
                };

                let Some(esc_outcome) = compile_dirty_module_objects(
                    frontend,
                    &check_out.topo_order,
                    &escalation_dirty,
                    esc_typed_skeleton,
                    esc_external_fns,
                    options.opt_level,
                    overflow_checks,
                    &options.target,
                    true,
                    &mir_us,
                    &codegen_us,
                )?
                else {
                    return Ok(None);
                };
                lowered_by_mod.extend(esc_outcome.lowered_map);

                let esc_recompiled = escalation_dirty
                    .iter()
                    .filter(|(mid, _, reuse)| {
                        reuse.is_none()
                            || esc_outcome
                                .compiled_meta
                                .get(mid)
                                .is_none_or(|(used_c, _)| *used_c)
                    })
                    .count();
                let esc_reused = escalation_dirty.len().saturating_sub(esc_recompiled);
                reused_count += esc_reused;
                modules_recompiled = all_modules.len().saturating_sub(reused_count);
            } else {
                modules_recompiled = all_modules.len().saturating_sub(reused_count);
            }
            cached_obj_paths = new_cached_obj_paths;
            modules_cached = reused_count;
        }
    }

    // Deduplicate and load/compile cached specialization objects (`objects/spec_*.o`)
    let mut spec_owners: BTreeMap<String, ModuleId> = BTreeMap::new();
    for &mid in &check_out.topo_order {
        for spec_name in frontend.module_spec_deps(mid) {
            spec_owners.entry(spec_name).or_insert(mid);
        }
    }
    let spec_sig_fp = if spec_owners.is_empty() {
        Fingerprint::ZERO
    } else {
        compute_specialization_project_sig_fingerprint(
            frontend,
            check_out.entry_id,
            &check_out.topo_order,
        )
    };
    let mut spec_obj_paths: Vec<PathBuf> = Vec::with_capacity(spec_owners.len());

    for (spec_fn_name, owner_mid) in &spec_owners {
        let spec_key =
            compute_specialization_object_key(build_cfg, spec_fn_name, spec_sig_fp, hybrid_c_active);
        let spec_path = objects_dir.join(format!("spec_{:016x}{:016x}.o", spec_key.0, spec_key.1));
        if is_valid_cached_object(&spec_path) {
            touch_cache_file(&spec_path);
            spec_obj_paths.push(spec_path);
            continue;
        }
        let cg = match lowered_by_mod.get(owner_mid).cloned() {
            Some(c) => c,
            None => match frontend.lower_module_for_codegen(*owner_mid, &check_out.topo_order) {
                Some(c) => {
                    lowered_by_mod.insert(*owner_mid, Arc::clone(&c));
                    c
                }
                None => return Ok(None),
            },
        };
        let Some(spec_fn) = cg.specializations.iter().find_map(|item| match item {
            Item::Function(f) if f.name == *spec_fn_name => Some(f),
            _ => None,
        }) else {
            return Ok(None);
        };
        let mut spec_typed = cg.typed.clone();
        spec_typed.expr_types = cg
            .spec_expr_types
            .get(spec_fn_name)
            .cloned()
            .unwrap_or_default();
        spec_typed.pattern_binding_types = cg
            .spec_pattern_binding_types
            .get(spec_fn_name)
            .cloned()
            .unwrap_or_default();
        spec_typed.method_resolutions = cg
            .spec_method_resolutions
            .get(spec_fn_name)
            .cloned()
            .unwrap_or_default();
        let spec_ext_fns = external_fn_sigs_from_typed(&spec_typed);
        let spec_prog = Program {
            items: vec![Item::Function(spec_fn.clone())],
        };
        let t_mir = Instant::now();
        let mut spec_mir = ichor_mir::lower_program(&spec_prog, &spec_typed);
        ichor_mir::optimize_mir_with_config(
            &mut spec_mir,
            ichor_mir::MirOptConfig {
                opt_level: options.opt_level,
                overflow_checks,
            },
        );
        mir_us.fetch_add(t_mir.elapsed().as_micros() as u64, Ordering::Relaxed);

        let use_c_spec = mir_uses_c_runtime_intrinsics(&spec_mir)
            || !cranelift_supports_mir(&spec_mir)
            || (hybrid_c_active && module_has_aggregate_abi_boundary(&spec_mir, &spec_ext_fns));
        let t_cg = Instant::now();
        let obj_bytes = if use_c_spec {
            compile_module_to_object_via_c(
                &spec_mir,
                &spec_ext_fns,
                options.opt_level,
                overflow_checks,
                &options.target,
            )
            .map_err(|d| vec![d])?
        } else {
            compile_module_to_object(&spec_mir, &spec_ext_fns, options.opt_level, overflow_checks)
                .map_err(|d| vec![d])?
        };
        write_file_atomic(&spec_path, &obj_bytes).map_err(|e| {
            vec![Diagnostic::error(
                "E0433",
                format!("failed to write cached specialization object file: {}", e),
                Span::dummy(),
            )]
        })?;
        codegen_us.fetch_add(t_cg.elapsed().as_micros() as u64, Ordering::Relaxed);
        spec_obj_paths.push(spec_path);
    }

    // Prepare optional cached C runtime object / ecosystem static library for hybrid linking
    let c_rt_obj = if rt_slices.any() {
        let c_driver = ichor_codegen::find_c_driver();
        let rt_cache_dir = ichor_codegen::c_runtime_cache::default_c_runtime_cache_dir();
        Some(
            ichor_codegen::c_runtime_cache::ensure_cached_c_runtime_in_dir(
                rt_slices,
                c_driver,
                options.opt_level,
                LtoMode::None,
                &options.target,
                SanitizerMode::None,
                &rt_cache_dir,
            )
            .map_err(|d| vec![d])?,
        )
    } else {
        None
    };
    let eco_static_lib = if rt_slices.needs_eco {
        Some(
            ichor_codegen::ecosystem_runtime_c::ensure_eco_runtime_static_lib(
                None,
                options.opt_level,
                &options.target,
                SanitizerMode::None,
                resolved_linker.platform,
            )
            .map_err(|d| vec![d])?,
        )
    } else {
        None
    };

    // Unlink any existing output binary before external linking so we never overwrite a
    // previously hard-linked `cached_bin` inode in place.
    let _ = std::fs::remove_file(out_path);

    let mut all_obj_paths: Vec<PathBuf> = all_modules.iter().map(|(_, p)| p.clone()).collect();
    all_obj_paths.extend(spec_obj_paths.iter().cloned());
    let link_us = match link_objects_via_cranelift_with_runtimes(
        &all_obj_paths,
        out_path,
        &resolved_linker,
        c_rt_obj.as_deref(),
        eco_static_lib.as_deref(),
        rt_slices.needs_sync,
        &options.link_options,
        SanitizerMode::None,
    ) {
        Ok(us) => us,
        Err(first_err) if modules_cached > 0 => {
            // Safe recovery if a cached `.o` was corrupted on disk despite header validation:
            // invalidate cached objects, recompile all modules cleanly, and retry linking once.
            for p in &cached_obj_paths {
                let _ = std::fs::remove_file(p);
            }
            let symbols_cover_all = check_out.resolved_symbols.is_some()
                && check_out.resolved_symbols_modules.len() == check_out.topo_order.len();
            let typed_skeleton: &ichor_typeck::TypedProgram = if symbols_cover_all {
                &check_out.resolved_symbols.as_ref().unwrap().typed
            } else {
                fallback_typed_skeleton
                    .get_or_insert_with(|| frontend.build_resolved_symbols(&check_out.topo_order))
            };
            let external_fns =
                external_fns_opt.unwrap_or_else(|| external_fn_sigs_from_typed(typed_skeleton));
            let all_modules_dirty: Vec<(ModuleId, PathBuf, Option<PathBuf>)> = all_modules
                .iter()
                .map(|(mid, p)| (*mid, p.clone(), None))
                .collect();
            if compile_dirty_module_objects(
                frontend,
                &check_out.topo_order,
                &all_modules_dirty,
                typed_skeleton,
                &external_fns,
                options.opt_level,
                overflow_checks,
                &options.target,
                hybrid_c_active,
                &mir_us,
                &codegen_us,
            )?
            .is_none()
            {
                return Ok(None);
            }
            modules_cached = 0;
            modules_recompiled = all_modules.len();
            let _ = std::fs::remove_file(out_path);
            link_objects_via_cranelift_with_runtimes(
                &all_obj_paths,
                out_path,
                &resolved_linker,
                c_rt_obj.as_deref(),
                eco_static_lib.as_deref(),
                rt_slices.needs_sync,
                &options.link_options,
                SanitizerMode::None,
            )
            .map_err(|_| vec![first_err])?
        }
        Err(e) => return Err(vec![e]),
    };

    // Persist full-binary cache via hard_link (fallback to copy) and save dirty query shards
    if std::fs::create_dir_all(cache_dir).is_ok() {
        let wrote_bin = link_or_copy_binary(out_path, cached_bin).is_ok();
        let _ = frontend.save_to_dir(cache_dir);
        let mut protected: Vec<PathBuf> = Vec::with_capacity(all_obj_paths.len() + 1);
        protected.push(cached_bin.to_path_buf());
        protected.extend(all_obj_paths.iter().cloned());
        prune_cache_dir_budgeted(
            cache_dir,
            &protected,
            modules_recompiled > 0 || wrote_bin,
            frontend.current_revision().0,
        );
    }

    let timings = PhaseTimings {
        lex_us: check_out.timings.lex_us,
        parse_us: check_out.timings.parse_us,
        typeck_us: check_out.timings.typeck_us,
        borrowck_us: check_out.timings.borrowck_us,
        mir_us: mir_us.load(Ordering::Relaxed) as u128,
        codegen_us: codegen_us.load(Ordering::Relaxed) as u128,
        link_us,
        linker_used: Some(resolved_linker.display_name),
        total_us: total_start.elapsed().as_micros(),
        cache_hit: false,
        modules_cached,
        modules_recompiled,
    };

    Ok(Some(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path.to_path_buf()),
        backend_used: Some(Backend::Cranelift),
        timings,
    }))
}

/// Runs only the static checking frontend (lex, parse, typeck, borrowck) with full error recovery.
pub fn check_source(source: &str) -> Result<PhaseTimings, Vec<Diagnostic>> {
    check_source_impl(source, None, &CheckOptions::default())
}

/// Runs static checking on in-memory source with configurable file name and diagnostic options.
pub fn check_source_with_options(
    source: &str,
    filename: &str,
    options: &CheckOptions,
) -> Result<PhaseTimings, Vec<Diagnostic>> {
    check_source_impl(source, Some(filename), options)
}

fn check_source_impl(
    source: &str,
    filename: Option<&str>,
    options: &CheckOptions,
) -> Result<PhaseTimings, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();
    let mut collector = DiagnosticCollector::with_max_errors_per_file(options.max_errors_per_file);

    let tag = |d: Diagnostic| -> Diagnostic {
        if let Some(f) = filename {
            d.with_file(f)
        } else {
            d
        }
    };

    let t = Instant::now();
    let (tokens, lex_errs) = ichor_lexer::lex_lossy(source);
    timings.lex_us = t.elapsed().as_micros();
    for d in lex_errs {
        collector.push(tag(d));
    }

    let t = Instant::now();
    let (mut ast, parse_errs) = ichor_parser::parse_lossy(&tokens);
    timings.parse_us = t.elapsed().as_micros();
    for d in parse_errs {
        collector.push(tag(d));
    }
    inject_builtin_prelude(&mut ast, None);

    let t = Instant::now();
    let (typed, type_errs) = ichor_typeck::check_program_lossy(&ast);
    timings.typeck_us = t.elapsed().as_micros();
    for d in type_errs {
        collector.push(tag(d));
    }

    let t = Instant::now();
    if let Err(borrow_errs) = ichor_borrowck::check_borrows(&ast, &typed) {
        for d in borrow_errs {
            collector.push(tag(d));
        }
    }
    timings.borrowck_us = t.elapsed().as_micros();

    timings.total_us = total_start.elapsed().as_micros();
    let final_diags = collector.finalize();
    if final_diags.is_empty() {
        Ok(timings)
    } else {
        Err(final_diags)
    }
}

/// Runs the full Ichor compilation pipeline.
pub fn compile_source(
    source: &str,
    options: &CompileOptions,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    let effective_linker = resolve_effective_linker_override(options.linker.as_deref(), None);

    // Validate explicit linker overrides and `--backend=native` target support upfront
    // so unsupported targets fail early with E0400 instead of misleading E0410 errors.
    if options.emit == EmitKind::Binary {
        if let Some(ref spec) = effective_linker {
            resolve_linker(Some(spec.as_str())).map_err(|d| vec![d])?;
        }
        if options.backend == Backend::Native {
            #[cfg(feature = "backend-native")]
            {
                validate_native_target().map_err(|d| vec![d])?;
            }
            #[cfg(not(feature = "backend-native"))]
            {
                return Err(vec![disabled_backend_error(Backend::Native)]);
            }
        }
    }

    // Check content-addressed incremental binary cache if configured
    let source_modules = [("<source>".to_string(), fingerprint_bytes(source.as_bytes()))];
    let compiler_version = active_toolchain_version();
    let build_cfg = BuildConfigFingerprint::from_compile_options(
        &compiler_version,
        options,
        effective_linker.as_deref(),
    );
    if options.emit == EmitKind::Binary {
        if let (Some(cache_dir), Some(out_path)) = (&options.cache_dir, &options.output_path) {
            let key = compute_full_bin_cache_key(&build_cfg, &source_modules);
            let cached = cache_dir.join(format!("{:016x}.bin", key));
            if cached.exists() && link_or_copy_binary(&cached, out_path).is_ok() {
                touch_cache_file(&cached);
                timings.cache_hit = true;
                timings.total_us = total_start.elapsed().as_micros();
                return Ok(CompileResult {
                    emitted_text: None,
                    output_binary: Some(out_path.clone()),
                    backend_used: Some(options.backend),
                    timings,
                });
            }
        }
    }

    let t = Instant::now();
    let tokens = ichor_lexer::lex(source)?;
    timings.lex_us = t.elapsed().as_micros();
    if options.emit == EmitKind::Tokens {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(format!("{:#?}", tokens)),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }

    let t = Instant::now();
    let mut ast = ichor_parser::parse(&tokens)?;
    if !options.test_mode {
        ast.items.retain(|item| match item {
            Item::Function(f) => !f.is_test_only(),
            Item::Import(imp) => !imp.is_test_only(),
            _ => true,
        });
    }
    timings.parse_us = t.elapsed().as_micros();
    if options.emit == EmitKind::Ast {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(format!("{:#?}", ast)),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }
    inject_builtin_prelude(&mut ast, None);

    let t = Instant::now();
    let typed = ichor_typeck::check_program(&ast)?;
    timings.typeck_us = t.elapsed().as_micros();

    let t = Instant::now();
    ichor_borrowck::check_borrows(&ast, &typed)?;
    timings.borrowck_us = t.elapsed().as_micros();

    let overflow_checks = options.overflow_checks_enabled();

    let t = Instant::now();
    let mut mir = ichor_mir::lower_program(&ast, &typed);
    let prune_dead = options.emit == EmitKind::Binary && mir.functions.len() >= 16;
    if prune_dead {
        ichor_mir::prune_unreachable_functions(&mut mir);
    }
    ichor_mir::optimize_mir_with_config(
        &mut mir,
        ichor_mir::MirOptConfig {
            opt_level: options.opt_level,
            overflow_checks,
        },
    );
    if prune_dead && options.opt_level > 0 {
        ichor_mir::prune_unreachable_functions(&mut mir);
    }
    timings.mir_us = t.elapsed().as_micros();

    if options.emit == EmitKind::Mir {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(mir.to_string()),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }

    if options.emit == EmitKind::Layout {
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(ichor_mir::format_layouts(&mir)),
            output_binary: None,
            backend_used: None,
            timings,
        });
    }

    if options.emit == EmitKind::C {
        let t = Instant::now();
        let c_code = ichor_codegen::try_emit_c_source_with_options(&mir, overflow_checks)
            .map_err(|d| vec![d])?;
        timings.codegen_us = t.elapsed().as_micros();
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(c_code),
            output_binary: None,
            backend_used: Some(Backend::C),
            timings,
        });
    }

    if options.emit == EmitKind::LlvmIr {
        let t = Instant::now();
        let ll_ir = ichor_codegen::try_emit_llvm_ir_with_options(
            &mir,
            &options.target,
            overflow_checks,
        )
        .map_err(|d| vec![d])?;
        timings.codegen_us = t.elapsed().as_micros();
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(ll_ir),
            output_binary: None,
            backend_used: Some(Backend::Llvm),
            timings,
        });
    }

    if options.emit == EmitKind::Clif {
        let t = Instant::now();
        let clif_ir =
            ichor_codegen::emit_clif_ir_with_options(&mir, options.opt_level, overflow_checks)
                .map_err(|d| vec![d])?;
        timings.codegen_us = t.elapsed().as_micros();
        timings.total_us = total_start.elapsed().as_micros();
        return Ok(CompileResult {
            emitted_text: Some(clif_ir),
            output_binary: None,
            backend_used: Some(Backend::Cranelift),
            timings,
        });
    }

    let out_path = options
        .output_path
        .clone()
        .unwrap_or_else(|| PathBuf::from("a.out"));

    let cg_res = ichor_codegen::compile_to_executable(
        &mir,
        &out_path,
        CodegenOptions {
            backend: options.backend,
            opt_level: options.opt_level,
            lto: options.lto,
            pgo: options.pgo.clone(),
            target: options.target.clone(),
            linker: effective_linker.clone(),
            sanitizer: options.sanitizer,
            overflow_checks: options.overflow_checks,
            codegen_units: None,
            thinlto_cache_dir: None,
            link_options: options.link_options.clone(),
        },
    )
    .map_err(|d| vec![d])?;
    timings.codegen_us = cg_res.codegen_us;
    timings.link_us = cg_res.link_us;
    timings.linker_used = cg_res.linker_used;

    // Populate incremental cache
    if let Some(cache_dir) = &options.cache_dir {
        if std::fs::create_dir_all(cache_dir).is_ok() {
            let key = compute_full_bin_cache_key(&build_cfg, &source_modules);
            let cached = cache_dir.join(format!("{:016x}.bin", key));
            let _ = link_or_copy_binary(&out_path, &cached);
            prune_cache_dir_with_env(cache_dir, &[cached]);
        }
    }

    timings.total_us = total_start.elapsed().as_micros();
    Ok(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path),
        backend_used: Some(cg_res.backend),
        timings,
    })
}

pub fn render_diagnostics(filename: &str, source: &str, diags: &[Diagnostic]) -> String {
    render_diagnostics_formatted(
        filename,
        source,
        diags,
        &RenderOptions {
            format: OutputFormat::Tty,
            color: ColorMode::Never,
            is_tty_override: Some(false),
        },
    )
}

/// Renders diagnostics using the specified output format (TTY, compact, JSON, or SARIF v2.1.0).
pub fn render_diagnostics_formatted(
    filename: &str,
    source: &str,
    diags: &[Diagnostic],
    options: &RenderOptions,
) -> String {
    let mut sources = HashMap::new();
    sources.insert(filename.to_string(), source.to_string());
    // Also load any other referenced files from disk if available
    for d in diags {
        if let Some(f) = &d.file {
            if !sources.contains_key(f) {
                if let Ok(content) = std::fs::read_to_string(f) {
                    sources.insert(f.clone(), content);
                }
            }
        }
    }
    render_diagnostics_with_format(&sources, filename, diags, options)
}

pub fn default_output_path(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a.out");
    input.with_file_name(stem)
}

fn resolve_effective_linker_override(
    cli_linker: Option<&str>,
    graph: Option<&PackageGraph>,
) -> Option<String> {
    if let Some(l) = cli_linker {
        return Some(l.to_string());
    }
    if let Ok(env_val) = std::env::var(LINKER_ENV_VAR) {
        if !env_val.trim().is_empty() {
            return Some(env_val);
        }
    }
    if let Some(g) = graph {
        if let Some(l) = &g.build_linker {
            if !l.trim().is_empty() {
                return Some(l.clone());
            }
        }
    }
    None
}
#[cfg(test)]
mod cache_unit_tests {
    use super::*;

    #[test]
    fn touch_cache_file_skips_fresh_and_updates_stale_mtime() {
        let dir = std::env::temp_dir().join(format!(
            "ichor_touch_test_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let fresh_file = dir.join("fresh.nat");
        let stale_file = dir.join("stale.nat");
        std::fs::write(&fresh_file, b"fresh").unwrap();
        std::fs::write(&stale_file, b"stale").unwrap();

        let now = SystemTime::now();
        // Set fresh_file mtime to 10s ago (< 60s threshold)
        let fresh_target = now - std::time::Duration::from_secs(10);
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&fresh_file)
                .unwrap();
            f.set_modified(fresh_target).unwrap();
        }
        let fresh_before = std::fs::metadata(&fresh_file).unwrap().modified().unwrap();
        touch_cache_file(&fresh_file);
        let fresh_after = std::fs::metadata(&fresh_file).unwrap().modified().unwrap();
        assert_eq!(
            fresh_before, fresh_after,
            "fresh cache file (< 60s old) must not have its mtime updated"
        );

        // Set stale_file mtime to 120s ago (> 60s threshold)
        let stale_target = now - std::time::Duration::from_secs(120);
        {
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&stale_file)
                .unwrap();
            f.set_modified(stale_target).unwrap();
        }
        let stale_before = std::fs::metadata(&stale_file).unwrap().modified().unwrap();
        touch_cache_file(&stale_file);
        let stale_after = std::fs::metadata(&stale_file).unwrap().modified().unwrap();
        assert!(
            stale_after > stale_before,
            "stale cache file (> 60s old) must have its mtime refreshed"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compute_module_object_key_distinguishes_hybrid_c_active() {
        let opts = CompileOptions {
            backend: Backend::Cranelift,
            opt_level: 0,
            ..CompileOptions::default()
        };
        let build_cfg = BuildConfigFingerprint::from_compile_options("0.1.0", &opts, None);
        let src_fp = Fingerprint(11, 22);
        let sig_fp = Fingerprint(33, 44);
        let key_cranelift =
            compute_module_object_key(&build_cfg, "lib.ichor", src_fp, sig_fp, false);
        let key_hybrid_c =
            compute_module_object_key(&build_cfg, "lib.ichor", src_fp, sig_fp, true);
        assert_ne!(
            key_cranelift, key_hybrid_c,
            "module object cache key must differ between Cranelift-only and hybrid-C ABI modes"
        );
        let spec_cranelift =
            compute_specialization_object_key(&build_cfg, "id__i64", sig_fp, false);
        let spec_hybrid_c =
            compute_specialization_object_key(&build_cfg, "id__i64", sig_fp, true);
        assert_ne!(
            spec_cranelift, spec_hybrid_c,
            "specialization object cache key must differ between Cranelift-only and hybrid-C ABI modes"
        );
    }

    #[test]
    fn canonical_build_config_fingerprint_changes_on_every_field_and_is_length_prefixed() {
        let dir = std::env::temp_dir().join(format!(
            "ichor_build_cfg_fp_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prof_path = dir.join("profile.profdata");
        std::fs::write(&prof_path, b"profile-data-v1").unwrap();

        let base = BuildConfigFingerprint::from_compile_options(
            "0.1.0",
            &CompileOptions::default(),
            None,
        );
        let modules = vec![("main.ichor".to_string(), fingerprint_bytes(b"fn main() {}"))];
        let src_fp = fingerprint_bytes(b"fn a() {}");
        let sig_fp = fingerprint_bytes(b"sig-v1");

        let base_fp = base.fingerprint();
        let base_bin = compute_full_bin_cache_key(&base, &modules);
        let base_obj = compute_module_object_key(&base, "a.ichor", src_fp, sig_fp, false);
        let base_nat = compute_native_module_key(&base, "a.ichor", src_fp, sig_fp);
        let base_spec_obj = compute_specialization_object_key(&base, "id__i64", sig_fp, false);
        let base_spec_nat = compute_specialization_native_key(&base, "id__i64", sig_fp);

        let assert_mutated_differs = |label: &str, mutated: &BuildConfigFingerprint| {
            assert_ne!(
                base_fp,
                mutated.fingerprint(),
                "BuildConfigFingerprint::fingerprint must change when `{}` changes",
                label
            );
            assert_ne!(
                base_bin,
                compute_full_bin_cache_key(mutated, &modules),
                "compute_full_bin_cache_key must change when `{}` changes",
                label
            );
            assert_ne!(
                base_obj,
                compute_module_object_key(mutated, "a.ichor", src_fp, sig_fp, false),
                "compute_module_object_key must change when `{}` changes",
                label
            );
            assert_ne!(
                base_nat,
                compute_native_module_key(mutated, "a.ichor", src_fp, sig_fp),
                "compute_native_module_key must change when `{}` changes",
                label
            );
            assert_ne!(
                base_spec_obj,
                compute_specialization_object_key(mutated, "id__i64", sig_fp, false),
                "compute_specialization_object_key must change when `{}` changes",
                label
            );
            assert_ne!(
                base_spec_nat,
                compute_specialization_native_key(mutated, "id__i64", sig_fp),
                "compute_specialization_native_key must change when `{}` changes",
                label
            );
        };

        let mut c = base.clone();
        c.compiler_version = "0.2.0".to_string();
        assert_mutated_differs("compiler_version", &c);

        let mut c = base.clone();
        c.target_triple = "aarch64-apple-darwin".to_string();
        assert_mutated_differs("target_triple", &c);

        let mut c = base.clone();
        c.target_arch = if base.target_arch == "x86_64" {
            "aarch64".to_string()
        } else {
            "x86_64".to_string()
        };
        assert_mutated_differs("target_arch", &c);

        let mut c = base.clone();
        c.target_os = if base.target_os == "linux" {
            "macos".to_string()
        } else {
            "linux".to_string()
        };
        assert_mutated_differs("target_os", &c);

        let mut c = base.clone();
        c.target_platform = if base.target_platform == TargetPlatform::Linux {
            TargetPlatform::MacOs
        } else {
            TargetPlatform::Linux
        };
        assert_mutated_differs("target_platform", &c);

        let mut c = base.clone();
        c.backend = Backend::Llvm;
        assert_mutated_differs("backend", &c);

        let mut c = base.clone();
        c.opt_level = 3;
        assert_mutated_differs("opt_level", &c);

        let mut c = base.clone();
        c.overflow_checks = !base.overflow_checks;
        assert_mutated_differs("overflow_checks", &c);

        let mut c = base.clone();
        c.target.target_cpu = Some("native".to_string());
        assert_mutated_differs("target.target_cpu", &c);

        let mut c = base.clone();
        c.target.target_features = vec!["+avx2".to_string()];
        assert_mutated_differs("target.target_features", &c);

        let mut c = base.clone();
        c.target.fast_math = true;
        assert_mutated_differs("target.fast_math", &c);

        let mut c = base.clone();
        c.lto = LtoMode::Thin;
        assert_mutated_differs("lto", &c);

        let mut pgo_gen_a = base.clone();
        pgo_gen_a.pgo = PgoMode::Generate(dir.join("pgo_a"));
        assert_mutated_differs("pgo::Generate", &pgo_gen_a);

        let mut pgo_gen_b = base.clone();
        pgo_gen_b.pgo = PgoMode::Generate(dir.join("pgo_b"));
        assert_ne!(
            pgo_gen_a.fingerprint(),
            pgo_gen_b.fingerprint(),
            "different PgoMode::Generate paths must yield distinct fingerprints"
        );

        let mut pgo_use = base.clone();
        pgo_use.pgo = PgoMode::Use(prof_path.clone());
        assert_mutated_differs("pgo::Use", &pgo_use);
        let pgo_use_v1_fp = pgo_use.fingerprint();
        let pgo_use_v1_bin = compute_full_bin_cache_key(&pgo_use, &modules);
        std::fs::write(&prof_path, b"profile-data-v2-different-counters").unwrap();
        assert_ne!(
            pgo_use_v1_fp,
            pgo_use.fingerprint(),
            "modifying PgoMode::Use profile file contents must invalidate fingerprint"
        );
        assert_ne!(
            pgo_use_v1_bin,
            compute_full_bin_cache_key(&pgo_use, &modules),
            "modifying PgoMode::Use profile file contents must invalidate full binary key"
        );

        let mut c = base.clone();
        c.sanitizer = SanitizerMode::Address;
        assert_mutated_differs("sanitizer", &c);

        let mut c = base.clone();
        c.test_mode = true;
        assert_mutated_differs("test_mode", &c);

        let mut c = base.clone();
        c.linker = Some("lld".to_string());
        assert_mutated_differs("linker", &c);

        let mut c = base.clone();
        c.link_options.search_paths.push(PathBuf::from("/tmp/lib"));
        assert_mutated_differs("link_options.search_paths", &c);

        let mut c = base.clone();
        c.link_options.libs.push("m".to_string());
        assert_mutated_differs("link_options.libs", &c);

        let mut c = base.clone();
        c.link_options
            .extra_args
            .push("--definitely-invalid-linker-flag".to_string());
        assert_mutated_differs("link_options.extra_args", &c);

        // Length-prefix ambiguity check: ["ab", "c"] vs ["a", "bc"] must hash differently.
        let mut split_a = base.clone();
        split_a.link_options.extra_args = vec!["ab".to_string(), "c".to_string()];
        let mut split_b = base.clone();
        split_b.link_options.extra_args = vec!["a".to_string(), "bc".to_string()];
        assert_ne!(
            split_a.fingerprint(),
            split_b.fingerprint(),
            "length-prefixed hashing must distinguish [\"ab\", \"c\"] from [\"a\", \"bc\"]"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn specialization_keys_change_when_any_module_signature_changes() {
        let base_cfg = BuildConfigFingerprint::from_compile_options(
            "0.1.0",
            &CompileOptions::default(),
            None,
        );
        let sig_a = fingerprint_bytes(b"project-sig-a");
        let sig_b = fingerprint_bytes(b"project-sig-b");
        assert_ne!(
            compute_specialization_object_key(&base_cfg, "eval__i64", sig_a, false),
            compute_specialization_object_key(&base_cfg, "eval__i64", sig_b, false),
            "compute_specialization_object_key must change when project signature changes"
        );
        assert_ne!(
            compute_specialization_object_key(&base_cfg, "eval__i64", sig_a, true),
            compute_specialization_object_key(&base_cfg, "eval__i64", sig_b, true),
            "compute_specialization_object_key (hybrid-C) must change when project signature changes"
        );
        assert_ne!(
            compute_specialization_native_key(&base_cfg, "eval__i64", sig_a),
            compute_specialization_native_key(&base_cfg, "eval__i64", sig_b),
            "compute_specialization_native_key must change when project signature changes"
        );

        let dir = std::env::temp_dir().join(format!(
            "ichor_spec_sig_unit_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let types_f = dir.join("types.ichor");
        let gen_f = dir.join("gen.ichor");
        let helper_f = dir.join("helper.ichor");
        let main_f = dir.join("main.ichor");

        let types_base = "const BONUS: i64 = 10;\n\
            struct Pair { a: i64, b: i64 }\n\
            enum Tag { A, B }\n\
            struct Box1 { first: i64, second: i64 }\n\
            struct Box2 { second: i64, first: i64 }\n\
            type BoxAlias = Box1;\n\
            fn make_box() -> BoxAlias {\n\
                return Box1 { first: 23, second: 29 };\n\
            }\n";
        let gen_base = "import types;\n\
            struct Holder<T> { first: T, second: i64 }\n\
            fn eval<T>(p: Pair, h: Holder<T>, bx: BoxAlias) -> i64 {\n\
                return p.a + h.second + BONUS + bx.first;\n\
            }\n";
        let helper_base = "fn helper_offset() -> i64 {\n    return 1;\n}\n";
        let main_base = "import types;\n\
            import gen;\n\
            import helper;\n\
            fn main() {\n\
                let p = Pair { a: 3, b: 7 };\n\
                let h = Holder::<i64> { first: 11, second: 17 };\n\
                let bx = make_box();\n\
                println(eval::<i64>(p, h, bx) + helper_offset());\n\
            }\n";

        std::fs::write(&types_f, types_base).unwrap();
        std::fs::write(&gen_f, gen_base).unwrap();
        std::fs::write(&helper_f, helper_base).unwrap();
        std::fs::write(&main_f, main_base).unwrap();

        let compute_keys = |frontend: &IncrementalFrontend| {
            let resolver = |cur: &Path, mod_path: &[String], span: Span| {
                resolve_import_path_flexible(cur, mod_path, span, None)
            };
            let query_opts = FrontendCheckOptions::default();
            let out = frontend.check_project(&main_f, &resolver, &query_opts);
            assert!(
                out.diagnostics.is_empty(),
                "expected clean check, got {:?}",
                out.diagnostics
            );
            let spec_sig = compute_specialization_project_sig_fingerprint(
                frontend,
                out.entry_id,
                &out.topo_order,
            );
            (
                spec_sig,
                compute_specialization_object_key(&base_cfg, "eval__i64", spec_sig, false),
                compute_specialization_native_key(&base_cfg, "eval__i64", spec_sig),
            )
        };

        let frontend = IncrementalFrontend::new("0.1.0");
        let (base_sig, base_obj, base_nat) = compute_keys(&frontend);

        // Non-generic function body edit must preserve specialization keys.
        frontend.next_revision();
        std::fs::write(&helper_f, "fn helper_offset() -> i64 {\n    return 99;\n}\n").unwrap();
        let (body_sig, body_obj, body_nat) = compute_keys(&frontend);
        assert_eq!(base_sig, body_sig, "body-only edit must keep project signature stable");
        assert_eq!(base_obj, body_obj, "body-only edit must keep spec object key stable");
        assert_eq!(base_nat, body_nat, "body-only edit must keep spec native key stable");

        // Each module signature change must invalidate both specialization keys.
        let mutations: Vec<(&str, &PathBuf, String)> = vec![
            (
                "non-generic struct field reorder",
                &types_f,
                types_base.replace("struct Pair { a: i64, b: i64 }", "struct Pair { b: i64, a: i64 }"),
            ),
            (
                "enum variant reorder",
                &types_f,
                types_base.replace("enum Tag { A, B }", "enum Tag { B, A }"),
            ),
            (
                "const initializer edit",
                &types_f,
                types_base.replace("const BONUS: i64 = 10;", "const BONUS: i64 = 42;"),
            ),
            (
                "type alias target edit",
                &types_f,
                types_base
                    .replace("type BoxAlias = Box1;", "type BoxAlias = Box2;")
                    .replace(
                        "return Box1 { first: 23, second: 29 };",
                        "return Box2 { second: 29, first: 23 };",
                    ),
            ),
            (
                "generic struct field reorder",
                &gen_f,
                gen_base.replace(
                    "struct Holder<T> { first: T, second: i64 }",
                    "struct Holder<T> { second: i64, first: T }",
                ),
            ),
        ];

        for (label, target_file, mutated_src) in mutations {
            std::fs::write(&types_f, types_base).unwrap();
            std::fs::write(&gen_f, gen_base).unwrap();
            std::fs::write(target_file, mutated_src).unwrap();
            frontend.next_revision();
            let (mut_sig, mut_obj, mut_nat) = compute_keys(&frontend);
            assert_ne!(
                base_sig, mut_sig,
                "specialization project signature must change on `{}`",
                label
            );
            assert_ne!(
                base_obj, mut_obj,
                "compute_specialization_object_key must change on `{}`",
                label
            );
            assert_ne!(
                base_nat, mut_nat,
                "compute_specialization_native_key must change on `{}`",
                label
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
