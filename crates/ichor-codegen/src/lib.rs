pub mod c_backend;
pub mod x86_64_backend;

use std::path::Path;

use ichor_mir::MirProgram;
use ichor_span::{Diagnostic, Span};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// Direct x86_64 Linux ELF64 machine code backend (sub-ms compile latency, zero external tools).
    Native,
    /// Optimizing C11 native backend via clang/cc (full language support, peak runtime speed).
    C,
    /// Automatically selects Native when opt_level == 0 and program is supported, else C.
    Auto,
}

#[derive(Debug, Clone, Copy)]
pub struct CodegenOptions {
    pub backend: Backend,
    pub opt_level: u8,
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            opt_level: 2,
        }
    }
}

pub fn emit_c_source(mir: &MirProgram) -> String {
    c_backend::generate_c(mir)
}

pub fn compile_to_executable(
    mir: &MirProgram,
    output_path: &Path,
    options: CodegenOptions,
) -> Result<Backend, Diagnostic> {
    let chosen = match options.backend {
        Backend::Native => Backend::Native,
        Backend::C => Backend::C,
        Backend::Auto => {
            if options.opt_level == 0 && x86_64_backend::supports_program(mir) {
                Backend::Native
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
