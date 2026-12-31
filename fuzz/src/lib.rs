//! Shared fuzzing harness abstraction for the Ichor compiler and standard library.
//!
//! Each fuzz target is implemented once via [`FuzzTarget`] and automatically exposed to:
//! - **libFuzzer** via `fuzz/drivers/libfuzzer_driver.c` (`LLVMFuzzerTestOneInput` +
//!   optional `LLVMFuzzerCustomMutator`).
//! - **AFL++** via `fuzz/drivers/afl_driver.c` (`afl-clang-fast` persistent mode).
//! - **Deterministic Replay** via `ichor-fuzz-replay` and `fuzz/drivers/replay_driver.c`.

pub mod mutator;
pub mod targets;

/// Hard upper bound on a single fuzz input to guarantee deterministic, bounded memory usage.
pub const MAX_FUZZ_INPUT_LEN: usize = 64 * 1024;

/// Common trait implemented by every Ichor fuzz target.
pub trait FuzzTarget {
    /// Canonical target name (matches directory names under `fuzz/corpus/` and `fuzz/regressions/`).
    const NAME: &'static str;

    /// Whether this target benefits from the structure-aware `.ichor` custom mutator.
    const STRUCTURE_AWARE: bool = false;

    /// Executes the target deterministically in-process with zero network or disk I/O.
    fn run(data: &[u8]);
}

/// Descriptor for runtime dispatch and corpus replay.
#[derive(Clone, Copy)]
pub struct TargetDescriptor {
    pub name: &'static str,
    pub structure_aware: bool,
    pub run: fn(&[u8]),
}

/// Complete registry of all compiler and standard library fuzz targets.
pub const ALL_TARGETS: &[TargetDescriptor] = &[
    TargetDescriptor {
        name: targets::lexer::LexerTarget::NAME,
        structure_aware: targets::lexer::LexerTarget::STRUCTURE_AWARE,
        run: targets::lexer::LexerTarget::run,
    },
    TargetDescriptor {
        name: targets::parser::ParserTarget::NAME,
        structure_aware: targets::parser::ParserTarget::STRUCTURE_AWARE,
        run: targets::parser::ParserTarget::run,
    },
    TargetDescriptor {
        name: targets::std_utf8::StdUtf8Target::NAME,
        structure_aware: targets::std_utf8::StdUtf8Target::STRUCTURE_AWARE,
        run: targets::std_utf8::StdUtf8Target::run,
    },
    TargetDescriptor {
        name: targets::std_numeric::StdNumericTarget::NAME,
        structure_aware: targets::std_numeric::StdNumericTarget::STRUCTURE_AWARE,
        run: targets::std_numeric::StdNumericTarget::run,
    },
    TargetDescriptor {
        name: targets::std_format::StdFormatTarget::NAME,
        structure_aware: targets::std_format::StdFormatTarget::STRUCTURE_AWARE,
        run: targets::std_format::StdFormatTarget::run,
    },
    TargetDescriptor {
        name: targets::std_collections::StdCollectionsTarget::NAME,
        structure_aware: targets::std_collections::StdCollectionsTarget::STRUCTURE_AWARE,
        run: targets::std_collections::StdCollectionsTarget::run,
    },
    TargetDescriptor {
        name: targets::std_ichor::StdIchorTarget::NAME,
        structure_aware: targets::std_ichor::StdIchorTarget::STRUCTURE_AWARE,
        run: targets::std_ichor::StdIchorTarget::run,
    },
    TargetDescriptor {
        name: targets::typeck_grammar::TypeckGrammarTarget::NAME,
        structure_aware: targets::typeck_grammar::TypeckGrammarTarget::STRUCTURE_AWARE,
        run: targets::typeck_grammar::TypeckGrammarTarget::run,
    },
    TargetDescriptor {
        name: targets::borrowck_grammar::BorrowckGrammarTarget::NAME,
        structure_aware: targets::borrowck_grammar::BorrowckGrammarTarget::STRUCTURE_AWARE,
        run: targets::borrowck_grammar::BorrowckGrammarTarget::run,
    },
    TargetDescriptor {
        name: targets::codegen_grammar::CodegenGrammarTarget::NAME,
        structure_aware: targets::codegen_grammar::CodegenGrammarTarget::STRUCTURE_AWARE,
        run: targets::codegen_grammar::CodegenGrammarTarget::run,
    },
    TargetDescriptor {
        name: targets::cranelift_codegen::CraneliftCodegenTarget::NAME,
        structure_aware: targets::cranelift_codegen::CraneliftCodegenTarget::STRUCTURE_AWARE,
        run: targets::cranelift_codegen::CraneliftCodegenTarget::run,
    },
    TargetDescriptor {
        name: targets::llvm_codegen::LlvmCodegenTarget::NAME,
        structure_aware: targets::llvm_codegen::LlvmCodegenTarget::STRUCTURE_AWARE,
        run: targets::llvm_codegen::LlvmCodegenTarget::run,
    },
    TargetDescriptor {
        name: targets::ffi_eco_rt::FfiEcoRtTarget::NAME,
        structure_aware: targets::ffi_eco_rt::FfiEcoRtTarget::STRUCTURE_AWARE,
        run: targets::ffi_eco_rt::FfiEcoRtTarget::run,
    },
    TargetDescriptor {
        name: targets::lsp::LspTarget::NAME,
        structure_aware: targets::lsp::LspTarget::STRUCTURE_AWARE,
        run: targets::lsp::LspTarget::run,
    },
    TargetDescriptor {
        name: targets::fmt::FmtTarget::NAME,
        structure_aware: targets::fmt::FmtTarget::STRUCTURE_AWARE,
        run: targets::fmt::FmtTarget::run,
    },
    TargetDescriptor {
        name: targets::lint::LintTarget::NAME,
        structure_aware: targets::lint::LintTarget::STRUCTURE_AWARE,
        run: targets::lint::LintTarget::run,
    },
    TargetDescriptor {
        name: targets::manifest::ManifestTarget::NAME,
        structure_aware: targets::manifest::ManifestTarget::STRUCTURE_AWARE,
        run: targets::manifest::ManifestTarget::run,
    },
    TargetDescriptor {
        name: targets::query::QueryTarget::NAME,
        structure_aware: targets::query::QueryTarget::STRUCTURE_AWARE,
        run: targets::query::QueryTarget::run,
    },
];

/// Looks up a fuzz target by its canonical name.
pub fn find_target(name: &str) -> Option<&'static TargetDescriptor> {
    ALL_TARGETS.iter().find(|t| t.name == name)
}

/// Runs a fuzz target by name with input size capping.
pub fn run_target_by_name(name: &str, data: &[u8]) -> Result<(), String> {
    let Some(target) = find_target(name) else {
        return Err(format!("unknown fuzz target `{}`", name));
    };
    let bounded = &data[..data.len().min(MAX_FUZZ_INPUT_LEN)];
    (target.run)(bounded);
    Ok(())
}

/// Helper to safely slice a raw C buffer with bounded length.
///
/// # Safety
/// `data` must be either null (when `size == 0`) or valid for `size` readable bytes.
#[inline]
unsafe fn slice_from_raw<'a>(data: *const u8, size: usize) -> &'a [u8] {
    if data.is_null() || size == 0 {
        return &[];
    }
    let len = size.min(MAX_FUZZ_INPUT_LEN);
    // SAFETY: Caller guarantees `data` is readable for at least `size` bytes.
    unsafe { std::slice::from_raw_parts(data, len) }
}

macro_rules! export_c_target {
    ($fn_name:ident, $target:ty) => {
        #[no_mangle]
        pub unsafe extern "C" fn $fn_name(data: *const u8, size: usize) {
            let input = unsafe { slice_from_raw(data, size) };
            <$target as FuzzTarget>::run(input);
        }
    };
}

export_c_target!(ichor_fuzz_target_fuzz_lexer, targets::lexer::LexerTarget);
export_c_target!(ichor_fuzz_target_fuzz_parser, targets::parser::ParserTarget);
export_c_target!(ichor_fuzz_target_fuzz_std_utf8, targets::std_utf8::StdUtf8Target);
export_c_target!(ichor_fuzz_target_fuzz_std_numeric, targets::std_numeric::StdNumericTarget);
export_c_target!(ichor_fuzz_target_fuzz_std_format, targets::std_format::StdFormatTarget);
export_c_target!(ichor_fuzz_target_fuzz_std_collections, targets::std_collections::StdCollectionsTarget);
export_c_target!(ichor_fuzz_target_fuzz_std_ichor, targets::std_ichor::StdIchorTarget);
export_c_target!(ichor_fuzz_target_fuzz_typeck_grammar, targets::typeck_grammar::TypeckGrammarTarget);
export_c_target!(ichor_fuzz_target_fuzz_borrowck_grammar, targets::borrowck_grammar::BorrowckGrammarTarget);
export_c_target!(ichor_fuzz_target_fuzz_codegen_grammar, targets::codegen_grammar::CodegenGrammarTarget);
export_c_target!(ichor_fuzz_target_fuzz_cranelift_codegen, targets::cranelift_codegen::CraneliftCodegenTarget);
export_c_target!(ichor_fuzz_target_fuzz_llvm_codegen, targets::llvm_codegen::LlvmCodegenTarget);
export_c_target!(ichor_fuzz_target_fuzz_ffi_eco_rt, targets::ffi_eco_rt::FfiEcoRtTarget);
export_c_target!(ichor_fuzz_target_fuzz_lsp, targets::lsp::LspTarget);
export_c_target!(ichor_fuzz_target_fuzz_fmt, targets::fmt::FmtTarget);
export_c_target!(ichor_fuzz_target_fuzz_lint, targets::lint::LintTarget);
export_c_target!(ichor_fuzz_target_fuzz_manifest, targets::manifest::ManifestTarget);
export_c_target!(ichor_fuzz_target_fuzz_query, targets::query::QueryTarget);

/// C ABI entry point for libFuzzer's `LLVMFuzzerCustomMutator` and AFL++ custom mutators.
///
/// Mutates `.ichor` source or grammar seed bytes in-place, returning the new byte length
/// (`<= max_size`).
#[no_mangle]
pub unsafe extern "C" fn ichor_fuzz_mutate_ichor(
    data: *mut u8,
    size: usize,
    max_size: usize,
    seed: u32,
) -> usize {
    if data.is_null() || max_size == 0 {
        return 0;
    }
    let cur_len = size.min(max_size).min(MAX_FUZZ_INPUT_LEN);
    let max_len = max_size.min(MAX_FUZZ_INPUT_LEN);
    // SAFETY: Caller provides a mutable buffer of capacity `max_size` with `size` initialized bytes.
    let buf = unsafe { std::slice::from_raw_parts_mut(data, max_len) };
    let mutated = mutator::mutate_ichor_bytes(&buf[..cur_len], max_len, seed as u64);
    let copy_len = mutated.len().min(max_len);
    buf[..copy_len].copy_from_slice(&mutated[..copy_len]);
    copy_len
}
