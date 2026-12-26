pub mod c_backend;
pub mod cranelift_backend;
pub mod llvm_backend;
pub mod sync_runtime_c;
pub mod sys_runtime_c;
pub mod x86_64_backend;

use std::path::{Path, PathBuf};

use ichor_mir::MirProgram;
use ichor_span::{Diagnostic, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Direct x86_64 Linux ELF64 machine code backend (sub-ms compile latency, zero external tools).
    Native,
    /// Pure-Rust Cranelift dev backend (fast in-memory x86_64 object codegen, full language support).
    Cranelift,
    /// Textual LLVM 18 IR release backend via host clang -O3 -march=native (AVX2/FMA vectorization).
    Llvm,
    /// Optimizing C11 native backend via clang/cc.
    C,
    /// Automatically selects Native when opt_level == 0 and supported, Cranelift for dev, or Llvm for release.
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LtoMode {
    #[default]
    None,
    Thin,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PgoMode {
    #[default]
    None,
    Generate(PathBuf),
    Use(PathBuf),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetConfig {
    /// Static target CPU selection (`-C target-cpu=...`, e.g., `native`, `x86-64`).
    pub target_cpu: Option<String>,
    /// Static target feature flags (`-C target-feature=+avx2,+fma,-bmi2`).
    pub target_features: Vec<String>,
    /// Explicit opt-in for fast-math reordering and FMA contraction (false by default).
    pub fast_math: bool,
}

/// Validates and normalizes a single target feature token (e.g. `+avx2`, `-sse4_2`, `bmi1`)
/// into `(enabled, llvm_feature_name, clang_flag_suffix)`.
pub fn parse_target_feature(raw: &str) -> Result<(bool, &'static str, &'static str), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("empty target feature".to_string());
    }
    let (enabled, name) = if let Some(rest) = trimmed.strip_prefix('+') {
        (true, rest)
    } else if let Some(rest) = trimmed.strip_prefix('-') {
        (false, rest)
    } else {
        (true, trimmed)
    };
    let (llvm_name, clang_name) = match name {
        "sse2" => ("sse2", "sse2"),
        "sse4_1" | "sse4.1" => ("sse4.1", "sse4.1"),
        "sse4_2" | "sse4.2" => ("sse4.2", "sse4.2"),
        "avx" => ("avx", "avx"),
        "avx2" => ("avx2", "avx2"),
        "fma" => ("fma", "fma"),
        "bmi1" | "bmi" => ("bmi", "bmi"),
        "bmi2" => ("bmi2", "bmi2"),
        "popcnt" => ("popcnt", "popcnt"),
        "lzcnt" => ("lzcnt", "lzcnt"),
        "f16c" => ("f16c", "f16c"),
        "avx512f" => ("avx512f", "avx512f"),
        other => {
            return Err(format!(
                "unsupported target feature `{}` (supported: sse2, sse4_1, sse4_2, avx, avx2, fma, bmi1, bmi2, popcnt, lzcnt, f16c, avx512f)",
                other
            ));
        }
    };
    Ok((enabled, llvm_name, clang_name))
}

#[derive(Debug, Clone)]
pub struct CodegenOptions {
    pub backend: Backend,
    pub opt_level: u8,
    pub lto: LtoMode,
    pub pgo: PgoMode,
    pub target: TargetConfig,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            opt_level: 2,
            lto: LtoMode::None,
            pgo: PgoMode::None,
            target: TargetConfig::default(),
        }
    }
}

pub fn emit_c_source(mir: &MirProgram) -> String {
    c_backend::generate_c(mir)
}

pub fn emit_llvm_ir(mir: &MirProgram) -> String {
    llvm_backend::generate_llvm_ir_with_target(mir, &TargetConfig::default())
}

pub fn emit_llvm_ir_with_target(mir: &MirProgram, target: &TargetConfig) -> String {
    llvm_backend::generate_llvm_ir_with_target(mir, target)
}

pub fn emit_clif_ir(mir: &MirProgram, opt_level: u8) -> Result<String, Diagnostic> {
    cranelift_backend::emit_clif_ir(mir, opt_level)
}

fn program_requires_llvm(mir: &MirProgram, target: &TargetConfig) -> bool {
    if target.target_cpu.is_some() || !target.target_features.is_empty() {
        return true;
    }
    for f in &mir.functions {
        if f.multiversion.is_some() {
            return true;
        }
        if matches!(f.return_type, ichor_typeck::Type::Simd { .. }) {
            return true;
        }
        for l in &f.locals {
            if matches!(l.ty, ichor_typeck::Type::Simd { .. }) {
                return true;
            }
        }
        for bb in &f.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    ichor_mir::MirStmt::SimdStore { .. } => return true,
                    ichor_mir::MirStmt::Assign(_, ichor_mir::Rvalue::SimdOp(_)) => return true,
                    ichor_mir::MirStmt::Call { callee, .. }
                        if matches!(
                            callee.as_str(),
                            "cpu_has_avx2" | "cpu_has_fma" | "cpu_has_sse4_2"
                        ) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

pub fn compile_to_executable(
    mir: &MirProgram,
    output_path: &Path,
    options: CodegenOptions,
) -> Result<Backend, Diagnostic> {
    let chosen = match options.backend {
        Backend::Native => Backend::Native,
        Backend::Cranelift => {
            if uses_c_runtime_intrinsics(mir) {
                Backend::C
            } else {
                Backend::Cranelift
            }
        }
        Backend::Llvm => {
            if uses_c_runtime_intrinsics(mir) {
                Backend::C
            } else {
                Backend::Llvm
            }
        }
        Backend::C => Backend::C,
        Backend::Auto => {
            if uses_c_runtime_intrinsics(mir) {
                Backend::C
            } else if program_requires_llvm(mir, &options.target) {
                Backend::Llvm
            } else if options.opt_level == 0 {
                if x86_64_backend::supports_program(mir) {
                    Backend::Native
                } else {
                    Backend::Cranelift
                }
            } else if options.opt_level >= 3 {
                Backend::Llvm
            } else {
                Backend::C
            }
        }
    };

    match chosen {
        Backend::Native => {
            x86_64_backend::compile_elf64(mir, output_path)?;
            Ok(Backend::Native)
        }
        Backend::Cranelift => {
            cranelift_backend::compile_via_cranelift(mir, output_path, options.opt_level)?;
            Ok(Backend::Cranelift)
        }
        Backend::Llvm => {
            llvm_backend::compile_via_llvm(
                mir,
                output_path,
                options.opt_level,
                options.lto,
                &options.pgo,
                &options.target,
            )?;
            Ok(Backend::Llvm)
        }
        Backend::C => {
            c_backend::compile_via_c(mir, output_path, options.opt_level, &options.target)?;
            Ok(Backend::C)
        }
        Backend::Auto => Err(Diagnostic::error(
            "E0400",
            "internal backend selection error",
            Span::dummy(),
        )),
    }
}

fn uses_c_runtime_intrinsics(mir: &MirProgram) -> bool {
    if !mir.extern_fns.is_empty() || !mir.statics.is_empty() {
        return true;
    }
    for func in &mir.functions {
        for l in &func.locals {
            if matches!(l.ty, ichor_typeck::Type::RawPtr { .. }) {
                return true;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let ichor_mir::MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("mem_")
                        || callee.starts_with("sys_")
                        || callee.starts_with("sync_")
                        || callee.starts_with("task_rt_")
                        || callee.starts_with("__ichor_fn_addr_")
                    {
                        return true;
                    }
                }
            }
        }
    }
    false
}
