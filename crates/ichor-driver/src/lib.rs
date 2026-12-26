use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ichor_ast::{Item, Program};
pub use ichor_codegen::{
    parse_target_feature, Backend, CodegenOptions, LtoMode, PgoMode, TargetConfig,
};
use ichor_span::{Diagnostic, Span};

/// Canonical file extension for Ichor source files (`.ichor`).
pub const SOURCE_EXTENSION: &str = "ichor";

/// Returns `true` if `path` has the required `.ichor` source file extension.
pub fn is_ichor_source_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext == SOURCE_EXTENSION)
        .unwrap_or(false)
}

/// Validates that `path` uses the required `.ichor` extension.
pub fn validate_source_path(path: &Path) -> Result<(), String> {
    if is_ichor_source_path(path) {
        Ok(())
    } else {
        Err(format!(
            "invalid source file `{}`: Ichor source files must use the `.{}` extension",
            path.display(),
            SOURCE_EXTENSION
        ))
    }
}

/// Validates the `.ichor` extension and reads the source file from disk.
pub fn load_source_file(path: &Path) -> Result<String, String> {
    validate_source_path(path)?;
    std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read `{}`: {}", path.display(), e))
}

/// Recursively discovers all `.ichor` source files under `root` in deterministic sorted order.
pub fn discover_source_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    if root.is_file() {
        validate_source_path(root)?;
        files.push(root.to_path_buf());
        return Ok(files);
    }
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("failed to read directory `{}`: {}", dir.display(), e))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| format!("failed to read entry in `{}`: {}", dir.display(), e))?;
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if is_ichor_source_path(&path) {
                out.push(path);
            }
        }
        Ok(())
    }
    walk(root, &mut files)?;
    files.sort();
    Ok(files)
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
}

impl Default for CompileOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            opt_level: 2,
            emit: EmitKind::Binary,
            output_path: None,
            cache_dir: None,
            lto: LtoMode::None,
            pgo: PgoMode::None,
            target: TargetConfig::default(),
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
    pub total_us: u128,
    pub cache_hit: bool,
}

impl PhaseTimings {
    pub fn format_summary(&self) -> String {
        if self.cache_hit {
            return format!(
                "timings: total={:.3}ms (incremental cache hit)",
                self.total_us as f64 / 1000.0
            );
        }
        format!(
            "timings: lex={:.3}ms parse={:.3}ms typeck={:.3}ms borrowck={:.3}ms mir={:.3}ms codegen={:.3}ms total={:.3}ms",
            self.lex_us as f64 / 1000.0,
            self.parse_us as f64 / 1000.0,
            self.typeck_us as f64 / 1000.0,
            self.borrowck_us as f64 / 1000.0,
            self.mir_us as f64 / 1000.0,
            self.codegen_us as f64 / 1000.0,
            self.total_us as f64 / 1000.0,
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

/// Resolves a module path like `["std", "alloc", "allocator"]` to a `.ichor` file path.
fn resolve_import_path(
    current_file: &Path,
    module_path: &[String],
    span: Span,
) -> Result<PathBuf, Diagnostic> {
    if module_path.is_empty() {
        return Err(Diagnostic::error(
            "E0120",
            "empty import path",
            span,
        ));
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

    // 3. Check relative to current working directory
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
    ))
}

/// Recursively loads, lexes, parses, and merges a `.ichor` file and all its transitive `import`s.
fn load_program_with_imports(
    entry_path: &Path,
    timings: &mut PhaseTimings,
) -> Result<(Program, String), Vec<Diagnostic>> {
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut active_stack: HashSet<PathBuf> = HashSet::new();
    let mut merged_items: Vec<Item> = Vec::new();
    let mut next_expr_id: usize = 0;
    let mut combined_source = String::new();

    fn visit(
        file_path: &Path,
        visited: &mut HashSet<PathBuf>,
        active_stack: &mut HashSet<PathBuf>,
        merged_items: &mut Vec<Item>,
        next_expr_id: &mut usize,
        combined_source: &mut String,
        timings: &mut PhaseTimings,
    ) -> Result<(), Vec<Diagnostic>> {
        let canonical = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        if visited.contains(&canonical) {
            return Ok(());
        }
        if active_stack.contains(&canonical) {
            return Err(vec![Diagnostic::error(
                "E0122",
                format!("circular module import involving `{}`", file_path.display()),
                Span::dummy(),
            )]);
        }
        active_stack.insert(canonical.clone());

        let source = load_source_file(file_path).map_err(|e| {
            vec![Diagnostic::error("E0123", e, Span::dummy())]
        })?;
        combined_source.push_str(&source);
        combined_source.push('\n');

        let t = Instant::now();
        let tokens = ichor_lexer::lex(&source)?;
        timings.lex_us += t.elapsed().as_micros();

        let t = Instant::now();
        let (prog, updated_id) = ichor_parser::parse_with_id_offset(&tokens, *next_expr_id)?;
        *next_expr_id = updated_id;
        timings.parse_us += t.elapsed().as_micros();

        // First recursively load all imported modules (dependencies before dependents)
        let mut own_items = Vec::new();
        for item in prog.items {
            match item {
                Item::Import(imp) => {
                    let target = resolve_import_path(file_path, &imp.path, imp.span)
                        .map_err(|d| vec![d])?;
                    visit(
                        &target,
                        visited,
                        active_stack,
                        merged_items,
                        next_expr_id,
                        combined_source,
                        timings,
                    )?;
                }
                other => own_items.push(other),
            }
        }

        merged_items.extend(own_items);
        active_stack.remove(&canonical);
        visited.insert(canonical);
        Ok(())
    }

    visit(
        entry_path,
        &mut visited,
        &mut active_stack,
        &mut merged_items,
        &mut next_expr_id,
        &mut combined_source,
        timings,
    )?;

    Ok((Program { items: merged_items }, combined_source))
}

/// Runs static checking on a `.ichor` file, resolving any `import` declarations.
pub fn check_file(path: &Path) -> Result<PhaseTimings, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    let (ast, _) = load_program_with_imports(path, &mut timings)?;

    let t = Instant::now();
    let typed = ichor_typeck::check_program(&ast)?;
    timings.typeck_us = t.elapsed().as_micros();

    let t = Instant::now();
    ichor_borrowck::check_borrows(&ast, &typed)?;
    timings.borrowck_us = t.elapsed().as_micros();

    timings.total_us = total_start.elapsed().as_micros();
    Ok(timings)
}

/// Runs the full compilation pipeline on a `.ichor` file, resolving any `import` declarations.
pub fn compile_file(
    path: &Path,
    options: &CompileOptions,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    // For token emission on a single file, delegate directly to compile_source
    if options.emit == EmitKind::Tokens {
        let src = load_source_file(path)
            .map_err(|e| vec![Diagnostic::error("E0123", e, Span::dummy())])?;
        return compile_source(&src, options);
    }

    let (ast, combined_source) = load_program_with_imports(path, &mut timings)?;

    if options.emit == EmitKind::Binary {
        if let (Some(cache_dir), Some(out_path)) = (&options.cache_dir, &options.output_path) {
            let key = content_hash(&combined_source, options.backend, options.opt_level, &options.target);
            let cached = cache_dir.join(format!("{:016x}.bin", key));
            if cached.exists() && std::fs::copy(&cached, out_path).is_ok() {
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

    let t = Instant::now();
    let mut mir = ichor_mir::lower_program(&ast, &typed);
    if options.opt_level > 0 {
        ichor_mir::optimize_mir(&mut mir);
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
        let c_code = ichor_codegen::emit_c_source(&mir);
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
        let ll_ir = ichor_codegen::emit_llvm_ir_with_target(&mir, &options.target);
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
        let clif_ir = ichor_codegen::emit_clif_ir(&mir, options.opt_level).map_err(|d| vec![d])?;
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

    let t = Instant::now();
    let backend_used = ichor_codegen::compile_to_executable(
        &mir,
        &out_path,
        CodegenOptions {
            backend: options.backend,
            opt_level: options.opt_level,
            lto: options.lto,
            pgo: options.pgo.clone(),
            target: options.target.clone(),
        },
    )
    .map_err(|d| vec![d])?;
    timings.codegen_us = t.elapsed().as_micros();

    if let Some(cache_dir) = &options.cache_dir {
        if std::fs::create_dir_all(cache_dir).is_ok() {
            let key = content_hash(&combined_source, options.backend, options.opt_level, &options.target);
            let cached = cache_dir.join(format!("{:016x}.bin", key));
            let _ = std::fs::copy(&out_path, cached);
        }
    }

    timings.total_us = total_start.elapsed().as_micros();
    Ok(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path),
        backend_used: Some(backend_used),
        timings,
    })
}

/// Runs only the static checking frontend (lex, parse, typeck, borrowck).
pub fn check_source(source: &str) -> Result<PhaseTimings, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    let t = Instant::now();
    let tokens = ichor_lexer::lex(source)?;
    timings.lex_us = t.elapsed().as_micros();

    let t = Instant::now();
    let ast = ichor_parser::parse(&tokens)?;
    timings.parse_us = t.elapsed().as_micros();

    let t = Instant::now();
    let typed = ichor_typeck::check_program(&ast)?;
    timings.typeck_us = t.elapsed().as_micros();

    let t = Instant::now();
    ichor_borrowck::check_borrows(&ast, &typed)?;
    timings.borrowck_us = t.elapsed().as_micros();

    timings.total_us = total_start.elapsed().as_micros();
    Ok(timings)
}

/// Runs the full Ichor compilation pipeline.
pub fn compile_source(
    source: &str,
    options: &CompileOptions,
) -> Result<CompileResult, Vec<Diagnostic>> {
    let total_start = Instant::now();
    let mut timings = PhaseTimings::default();

    // Check content-addressed incremental binary cache if configured
    if options.emit == EmitKind::Binary {
        if let (Some(cache_dir), Some(out_path)) = (&options.cache_dir, &options.output_path) {
            let key = content_hash(source, options.backend, options.opt_level, &options.target);
            let cached = cache_dir.join(format!("{:016x}.bin", key));
            if cached.exists() && std::fs::copy(&cached, out_path).is_ok() {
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
    let ast = ichor_parser::parse(&tokens)?;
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

    let t = Instant::now();
    let typed = ichor_typeck::check_program(&ast)?;
    timings.typeck_us = t.elapsed().as_micros();

    let t = Instant::now();
    ichor_borrowck::check_borrows(&ast, &typed)?;
    timings.borrowck_us = t.elapsed().as_micros();

    let t = Instant::now();
    let mut mir = ichor_mir::lower_program(&ast, &typed);
    if options.opt_level > 0 {
        ichor_mir::optimize_mir(&mut mir);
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
        let c_code = ichor_codegen::emit_c_source(&mir);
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
        let ll_ir = ichor_codegen::emit_llvm_ir_with_target(&mir, &options.target);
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
        let clif_ir = ichor_codegen::emit_clif_ir(&mir, options.opt_level).map_err(|d| vec![d])?;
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

    let t = Instant::now();
    let backend_used = ichor_codegen::compile_to_executable(
        &mir,
        &out_path,
        CodegenOptions {
            backend: options.backend,
            opt_level: options.opt_level,
            lto: options.lto,
            pgo: options.pgo.clone(),
            target: options.target.clone(),
        },
    )
    .map_err(|d| vec![d])?;
    timings.codegen_us = t.elapsed().as_micros();

    // Populate incremental cache
    if let Some(cache_dir) = &options.cache_dir {
        if std::fs::create_dir_all(cache_dir).is_ok() {
            let key = content_hash(source, options.backend, options.opt_level, &options.target);
            let cached = cache_dir.join(format!("{:016x}.bin", key));
            let _ = std::fs::copy(&out_path, cached);
        }
    }

    timings.total_us = total_start.elapsed().as_micros();
    Ok(CompileResult {
        emitted_text: None,
        output_binary: Some(out_path),
        backend_used: Some(backend_used),
        timings,
    })
}

pub fn render_diagnostics(filename: &str, source: &str, diags: &[Diagnostic]) -> String {
    let mut out = String::new();
    for d in diags {
        out.push_str(&d.render(filename, source));
    }
    out
}

pub fn default_output_path(input: &Path) -> PathBuf {
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("a.out");
    input.with_file_name(stem)
}

fn content_hash(source: &str, backend: Backend, opt_level: u8, target: &TargetConfig) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in source.as_bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let b_tag = match backend {
        Backend::Native => 1u64,
        Backend::C => 2u64,
        Backend::Auto => 3u64,
        Backend::Cranelift => 4u64,
        Backend::Llvm => 5u64,
    };
    h ^= b_tag;
    h = h.wrapping_mul(0x100000001b3);
    h ^= opt_level as u64;
    h = h.wrapping_mul(0x100000001b3);
    if let Some(cpu) = &target.target_cpu {
        for &b in cpu.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    for feat in &target.target_features {
        for &b in feat.as_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h ^= target.fast_math as u64;
    h = h.wrapping_mul(0x100000001b3);
    h
}
