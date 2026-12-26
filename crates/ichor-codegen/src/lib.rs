pub mod c_backend;
pub mod cranelift_backend;
pub mod llvm_backend;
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

#[derive(Debug, Clone)]
pub struct CodegenOptions {
    pub backend: Backend,
    pub opt_level: u8,
    pub lto: LtoMode,
    pub pgo: PgoMode,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            opt_level: 2,
            lto: LtoMode::None,
            pgo: PgoMode::None,
        }
    }
}

pub fn emit_c_source(mir: &MirProgram) -> String {
    c_backend::generate_c(mir)
}

pub fn emit_llvm_ir(mir: &MirProgram) -> String {
    llvm_backend::generate_llvm_ir(mir)
}

pub fn emit_clif_ir(mir: &MirProgram, opt_level: u8) -> Result<String, Diagnostic> {
    cranelift_backend::emit_clif_ir(mir, opt_level)
}

pub fn compile_to_executable(
    mir: &MirProgram,
    output_path: &Path,
    options: CodegenOptions,
) -> Result<Backend, Diagnostic> {
    let chosen = match options.backend {
        Backend::Native => Backend::Native,
        Backend::Cranelift => Backend::Cranelift,
        Backend::Llvm => Backend::Llvm,
        Backend::C => Backend::C,
        Backend::Auto => {
            if options.opt_level == 0 {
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
            )?;
            Ok(Backend::Llvm)
        }
        Backend::C => {
            c_backend::compile_via_c(mir, output_path, options.opt_level)?;
            Ok(Backend::C)
        }
        Backend::Auto => Err(Diagnostic::error(
            "E0400",
            "internal backend selection error",
            Span::dummy(),
        )),
    }
}
