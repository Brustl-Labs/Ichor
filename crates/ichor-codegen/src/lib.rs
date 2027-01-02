#[cfg(feature = "backend-c")]
pub mod c_backend;
pub mod c_runtime_cache;
pub mod cgu;
#[cfg(feature = "backend-cranelift")]
pub mod cranelift_backend;
pub mod ecosystem_runtime_c;
pub mod exec;
pub mod linker;
#[cfg(feature = "backend-llvm")]
pub mod llvm_backend;
pub mod std_runtime_c;
pub mod rt_bridge_c;
pub mod sync_runtime_c;
pub mod sys_runtime_c;
#[cfg(feature = "backend-native")]
pub mod x86_64_backend;

use std::path::{Path, PathBuf};
#[cfg(feature = "backend-native")]
use std::time::Instant;

use ichor_ir_types::Type;
use ichor_mir::{MirProgram, MirStmt};
use ichor_span::{Diagnostic, Span};

#[cfg(feature = "backend-c")]
pub use c_backend::compile_module_to_object_via_c;
#[cfg(feature = "backend-cranelift")]
pub use cranelift_backend::{
    compile_module_to_object, cranelift_supports_mir, link_objects_via_cranelift,
    link_objects_via_cranelift_with_runtimes,
};
pub use exec::{
    command_output, command_spawn, command_status, is_etxtbsy, retry_on_etxtbsy, ExecCommandExt,
    DEFAULT_ETXTBSY_MAX_ATTEMPTS,
};
#[cfg(feature = "backend-native")]
pub use x86_64_backend::{
    compile_module_artifact, is_host_supported as native_host_supported,
    is_supported_target_arch_os as native_supports_target_arch_os, link_module_artifacts,
    link_module_artifacts_to_file, supports_program as native_supports_mir,
    validate_host_target as validate_native_target,
    validate_target_for_arch_os as validate_native_target_for_arch_os, NativeModuleArtifact,
    NATIVE_MODULE_MAGIC, NATIVE_MODULE_VERSION,
};
pub use linker::{
    default_link_threads, discover_linker_with_lookup, emit_fallback_warning_once, find_c_driver,
    find_link_driver, find_link_driver_with_lookup, resolve_linker, LinkerKind, ResolvedLinker,
    TargetPlatform, LINKER_ENV_VAR,
};

/// Signature of a user function defined in another compilation unit (module)
/// that may be called via `Linkage::Import` from an object compilation unit.
#[derive(Debug, Clone)]
pub struct ExternalFnSig {
    pub name: String,
    pub params: Vec<Type>,
    pub return_type: Type,
}

/// Returns true if a type is passed/returned via pointer/sret in the uniform Ichor ABI.
/// Including `Type::Simd` guarantees identical SysV ABI across multiversioned ISA clones
/// (e.g., baseline SSE2 vs AVX2), while SROA promotes all local vectors to YMM/XMM registers.
#[cfg_attr(
    not(any(feature = "backend-llvm", feature = "backend-cranelift")),
    allow(dead_code)
)]
pub(crate) fn is_aggregate(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Struct(_) | Type::Enum(_) | Type::Array { .. } | Type::Simd { .. }
    )
}

pub(crate) fn program_uses_sys_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("sys_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn program_uses_sync_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for l in &func.locals {
            if matches!(&l.ty, Type::Struct(n) if Type::is_lock_guard_struct(n)) {
                return true;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("sync_") || callee.starts_with("task_rt_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn program_uses_mem_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("mem_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

pub(crate) fn program_uses_rt_bridge(mir: &MirProgram) -> bool {
    mir.extern_fns.iter().any(|e| e.name.starts_with("ichor_rt_"))
}

pub(crate) fn program_uses_eco_intrinsics(mir: &MirProgram) -> bool {
    for func in &mir.functions {
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                if let MirStmt::Call { callee, .. } = stmt {
                    if callee.starts_with("eco_") {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// Returns a structured `E0400` diagnostic when a codegen backend disabled at compile time is selected.
pub fn disabled_backend_error(backend: Backend) -> Diagnostic {
    let (name, feature) = match backend {
        Backend::Native => ("native", "backend-native"),
        Backend::Cranelift => ("cranelift", "backend-cranelift"),
        Backend::Llvm => ("llvm", "backend-llvm"),
        Backend::C => ("c", "backend-c"),
        Backend::Auto => ("auto", "default"),
    };
    Diagnostic::error(
        "E0400",
        format!(
            "codegen backend `{}` is disabled in this build; rebuild with Cargo feature `{}` enabled",
            name, feature
        ),
        Span::dummy(),
    )
}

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

/// Sanitizer instrumentation profile for C-backend compilation and linking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SanitizerMode {
    #[default]
    None,
    /// AddressSanitizer (`-fsanitize=address`).
    Address,
    /// UndefinedBehaviorSanitizer (`-fsanitize=undefined -fno-sanitize-recover=all`).
    Undefined,
    /// Combined AddressSanitizer + UndefinedBehaviorSanitizer.
    AddressAndUndefined,
    /// ThreadSanitizer (`-fsanitize=thread`).
    Thread,
}

impl SanitizerMode {
    pub fn is_enabled(self) -> bool {
        self != Self::None
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "none" | "off" => Ok(Self::None),
            "asan" | "address" => Ok(Self::Address),
            "ubsan" | "undefined" => Ok(Self::Undefined),
            "asan+ubsan" | "address+undefined" | "ubsan+asan" | "undefined+address" => {
                Ok(Self::AddressAndUndefined)
            }
            "tsan" | "thread" => Ok(Self::Thread),
            other => Err(format!(
                "unsupported sanitizer `{}` (supported: none, asan, ubsan, asan+ubsan, tsan)",
                other
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Address => "asan",
            Self::Undefined => "ubsan",
            Self::AddressAndUndefined => "asan+ubsan",
            Self::Thread => "tsan",
        }
    }

    pub fn compiler_flags(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::Address => &["-fsanitize=address", "-fno-omit-frame-pointer", "-g"],
            Self::Undefined => &[
                "-fsanitize=undefined",
                "-fno-sanitize-recover=all",
                "-fno-omit-frame-pointer",
                "-g",
            ],
            Self::AddressAndUndefined => &[
                "-fsanitize=address,undefined",
                "-fno-sanitize-recover=all",
                "-fno-omit-frame-pointer",
                "-g",
            ],
            Self::Thread => &["-fsanitize=thread", "-fno-omit-frame-pointer", "-g"],
        }
    }

    pub fn link_flags(self) -> &'static [&'static str] {
        match self {
            Self::None => &[],
            Self::Address => &["-fsanitize=address"],
            Self::Undefined => &["-fsanitize=undefined"],
            Self::AddressAndUndefined => &["-fsanitize=address,undefined"],
            Self::Thread => &["-fsanitize=thread"],
        }
    }
}

/// Target CPU architecture recognized by the Ichor codegen pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetArch {
    X86_64,
    Aarch64,
    Other,
}

impl TargetArch {
    /// Returns the compile-time host CPU architecture.
    pub fn host() -> Self {
        Self::from_arch(std::env::consts::ARCH)
    }

    /// Parses a Rust `std::env::consts::ARCH` (or common alias like `arm64`/`amd64`) into `TargetArch`.
    pub fn from_arch(arch: &str) -> Self {
        match arch.trim().to_ascii_lowercase().as_str() {
            "x86_64" | "amd64" => Self::X86_64,
            "aarch64" | "arm64" => Self::Aarch64,
            _ => Self::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::X86_64 => "x86_64",
            Self::Aarch64 => "aarch64",
            Self::Other => "unknown",
        }
    }
}

/// Returns the C/LLVM compiler flag for selecting `cpu` on `arch`.
///
/// On `x86_64`, GCC/Clang accept `-march=<cpu>` (including `-march=native`).
/// On `aarch64` (macOS Apple Clang and Linux Clang/GCC), `-march=native` is rejected
/// by Apple Clang and older Clang drivers, whereas `-mcpu=<cpu>` (including `-mcpu=native`)
/// is supported across macOS and Linux.
pub fn target_cpu_compiler_flag_for_arch(arch: &str, cpu: &str) -> String {
    match TargetArch::from_arch(arch) {
        TargetArch::Aarch64 => format!("-mcpu={}", cpu),
        TargetArch::X86_64 | TargetArch::Other => format!("-march={}", cpu),
    }
}

/// Returns the C/LLVM compiler flag for selecting `cpu` on the current host architecture.
pub fn host_target_cpu_flag(cpu: &str) -> String {
    target_cpu_compiler_flag_for_arch(std::env::consts::ARCH, cpu)
}

/// Returns the canonical LLVM/Rust-style target triple for `(arch, os)`.
pub fn target_triple_for(arch: &str, os: &str) -> String {
    match (TargetArch::from_arch(arch), TargetPlatform::from_os(os)) {
        (TargetArch::X86_64, TargetPlatform::Linux) => "x86_64-pc-linux-gnu".to_string(),
        (TargetArch::Aarch64, TargetPlatform::Linux) => "aarch64-unknown-linux-gnu".to_string(),
        (TargetArch::X86_64, TargetPlatform::MacOs) => "x86_64-apple-darwin".to_string(),
        (TargetArch::Aarch64, TargetPlatform::MacOs) => "aarch64-apple-darwin".to_string(),
        (TargetArch::X86_64, TargetPlatform::Windows) => "x86_64-pc-windows-msvc".to_string(),
        (TargetArch::Aarch64, TargetPlatform::Windows) => "aarch64-pc-windows-msvc".to_string(),
        _ => format!("{}-unknown-{}", arch, os),
    }
}

/// Returns the canonical target triple for the current host.
pub fn host_target_triple() -> String {
    target_triple_for(std::env::consts::ARCH, std::env::consts::OS)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetConfig {
    /// Static target CPU selection (`-C target-cpu=...`, e.g., `native`, `x86-64`, `apple-m1`).
    pub target_cpu: Option<String>,
    /// Static target feature flags (`-C target-feature=+avx2,+fma,-bmi2`).
    pub target_features: Vec<String>,
    /// Explicit opt-in for fast-math reordering and FMA contraction (false by default).
    pub fast_math: bool,
}

/// Validates and normalizes a single target feature token (e.g. `+avx2`, `-sse4_2`, `bmi1`, `+neon`)
/// into `(enabled, llvm_feature_name, clang_flag_suffix)`.
///
/// An empty `clang_flag_suffix` indicates the feature should be emitted in LLVM IR target-features
/// attributes without passing a `-m<name>` driver flag to `clang`.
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
        // ARM64 / AArch64 LLVM target features
        "neon" => ("neon", ""),
        "crc" => ("crc", ""),
        "aes" => ("aes", ""),
        "sha2" => ("sha2", ""),
        "dotprod" => ("dotprod", ""),
        "fp16" | "fullfp16" => ("fullfp16", ""),
        "lse" => ("lse", ""),
        "sve" => ("sve", ""),
        "sve2" => ("sve2", ""),
        other => {
            return Err(format!(
                "unsupported target feature `{}` (supported: sse2, sse4_1, sse4_2, avx, avx2, fma, bmi1, bmi2, popcnt, lzcnt, f16c, avx512f, neon, crc, aes, sha2, dotprod, fp16, lse, sve, sve2)",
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
    /// Optional explicit linker override (`--linker=<name|path>`, `ICHOR_LINKER`, or `ichor.toml`).
    pub linker: Option<String>,
    /// Optional C-backend sanitizer instrumentation profile (ASan, UBSan, ASan+UBSan, TSan).
    pub sanitizer: SanitizerMode,
    /// Optional explicit integer overflow-check override (`None` = enabled when `opt_level == 0`).
    pub overflow_checks: Option<bool>,
    /// Optional explicit number of parallel codegen units (`None` = auto based on function count & CPU cores).
    pub codegen_units: Option<usize>,
    /// Optional ThinLTO cache directory passed to supported linkers (`LLD`, `Mold`).
    pub thinlto_cache_dir: Option<PathBuf>,
    /// External C/POSIX linker flags (`-L`, `-l`, `--link-arg`) for FFI interop.
    pub link_options: LinkOptions,
}

/// External C/POSIX linker options (`-L`, `-l`, `--link-arg`) for FFI interop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkOptions {
    pub search_paths: Vec<PathBuf>,
    pub libs: Vec<String>,
    pub extra_args: Vec<String>,
}

impl LinkOptions {
    pub fn is_empty(&self) -> bool {
        self.search_paths.is_empty() && self.libs.is_empty() && self.extra_args.is_empty()
    }

    /// Appends `-L<dir>`, extra linker args, and `-l<lib>` in linker-friendly order.
    pub fn apply_to_command(&self, cmd: &mut std::process::Command) {
        for dir in &self.search_paths {
            cmd.arg(format!("-L{}", dir.display()));
        }
        for arg in &self.extra_args {
            cmd.arg(arg);
        }
        for lib in &self.libs {
            cmd.arg(format!("-l{}", lib));
        }
    }
}

impl CodegenOptions {
    /// Returns `true` when integer arithmetic overflow traps are active.
    pub fn overflow_checks_enabled(&self) -> bool {
        self.overflow_checks.unwrap_or(self.opt_level == 0)
    }
}

impl Default for CodegenOptions {
    fn default() -> Self {
        Self {
            backend: Backend::Auto,
            opt_level: 0,
            lto: LtoMode::None,
            pgo: PgoMode::None,
            target: TargetConfig::default(),
            linker: None,
            sanitizer: SanitizerMode::None,
            overflow_checks: None,
            codegen_units: None,
            thinlto_cache_dir: None,
            link_options: LinkOptions::default(),
        }
    }
}

/// Output metadata from compiling MIR to a native executable, including separate
/// codegen and link-phase timings and the resolved linker name.
#[derive(Debug, Clone)]
pub struct CodegenResult {
    pub backend: Backend,
    pub codegen_us: u128,
    pub link_us: u128,
    pub linker_used: Option<String>,
    pub linker_warning: Option<String>,
}

#[cfg(feature = "backend-c")]
pub fn emit_c_source(mir: &MirProgram) -> String {
    c_backend::generate_c(mir)
}

#[cfg(feature = "backend-c")]
pub fn emit_c_source_with_options(mir: &MirProgram, overflow_checks: bool) -> String {
    c_backend::generate_c_with_options(mir, overflow_checks)
}

pub fn try_emit_c_source_with_options(
    mir: &MirProgram,
    overflow_checks: bool,
) -> Result<String, Diagnostic> {
    #[cfg(feature = "backend-c")]
    {
        Ok(c_backend::generate_c_with_options(mir, overflow_checks))
    }
    #[cfg(not(feature = "backend-c"))]
    {
        let _ = (mir, overflow_checks);
        Err(disabled_backend_error(Backend::C))
    }
}

#[cfg(feature = "backend-llvm")]
pub fn emit_llvm_ir(mir: &MirProgram) -> String {
    llvm_backend::generate_llvm_ir_with_target(mir, &TargetConfig::default())
}

#[cfg(feature = "backend-llvm")]
pub fn emit_llvm_ir_with_target(mir: &MirProgram, target: &TargetConfig) -> String {
    llvm_backend::generate_llvm_ir_with_target(mir, target)
}

#[cfg(feature = "backend-llvm")]
pub fn emit_llvm_ir_with_options(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
) -> String {
    llvm_backend::generate_llvm_ir_with_options(mir, target, overflow_checks)
}

pub fn try_emit_llvm_ir_with_options(
    mir: &MirProgram,
    target: &TargetConfig,
    overflow_checks: bool,
) -> Result<String, Diagnostic> {
    #[cfg(feature = "backend-llvm")]
    {
        Ok(llvm_backend::generate_llvm_ir_with_options(
            mir,
            target,
            overflow_checks,
        ))
    }
    #[cfg(not(feature = "backend-llvm"))]
    {
        let _ = (mir, target, overflow_checks);
        Err(disabled_backend_error(Backend::Llvm))
    }
}

pub fn emit_clif_ir(mir: &MirProgram, opt_level: u8) -> Result<String, Diagnostic> {
    #[cfg(feature = "backend-cranelift")]
    {
        cranelift_backend::emit_clif_ir(mir, opt_level)
    }
    #[cfg(not(feature = "backend-cranelift"))]
    {
        let _ = (mir, opt_level);
        Err(disabled_backend_error(Backend::Cranelift))
    }
}

pub fn emit_clif_ir_with_options(
    mir: &MirProgram,
    opt_level: u8,
    overflow_checks: bool,
) -> Result<String, Diagnostic> {
    #[cfg(feature = "backend-cranelift")]
    {
        cranelift_backend::emit_clif_ir_with_options(mir, opt_level, overflow_checks)
    }
    #[cfg(not(feature = "backend-cranelift"))]
    {
        let _ = (mir, opt_level, overflow_checks);
        Err(disabled_backend_error(Backend::Cranelift))
    }
}

fn program_requires_llvm(mir: &MirProgram, target: &TargetConfig) -> bool {
    if target.target_cpu.is_some() || !target.target_features.is_empty() {
        return true;
    }
    for f in &mir.functions {
        if f.multiversion.is_some() {
            return true;
        }
        if matches!(f.return_type, Type::Simd { .. }) {
            return true;
        }
        for l in &f.locals {
            if matches!(l.ty, Type::Simd { .. }) {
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

/// Resolves the concrete backend for a given `(arch, os)` target, validating that
/// explicit `Backend::Native` requests are supported on the target architecture/OS
/// before running codegen or MIR eligibility checks.
pub fn select_backend_for_target(
    mir: &MirProgram,
    options: &CodegenOptions,
    arch: &str,
    os: &str,
) -> Result<Backend, Diagnostic> {
    let _ = (arch, os);
    match options.backend {
        Backend::Native => {
            #[cfg(not(feature = "backend-native"))]
            {
                Err(disabled_backend_error(Backend::Native))
            }
            #[cfg(feature = "backend-native")]
            {
                x86_64_backend::validate_target_for_arch_os(arch, os)?;
                if options.sanitizer.is_enabled() {
                    return Err(Diagnostic::error(
                        "E0414",
                        format!(
                            "native backend does not support sanitizer `{}`; use `--backend=c` or `--backend=auto`",
                            options.sanitizer.as_str()
                        ),
                        Span::dummy(),
                    ));
                }
                if !options.link_options.is_empty() {
                    return Err(Diagnostic::error(
                        "E0415",
                        "native backend emits standalone ELF64 binaries without external linking; use `--backend=auto`, `--backend=c`, `--backend=cranelift`, or `--backend=llvm` when passing `-l`/`-L`/`--link-arg`",
                        Span::dummy(),
                    ));
                }
                Ok(Backend::Native)
            }
        }
        Backend::Cranelift => {
            if options.sanitizer.is_enabled() || uses_c_runtime_intrinsics(mir) {
                #[cfg(feature = "backend-c")]
                {
                    Ok(Backend::C)
                }
                #[cfg(not(feature = "backend-c"))]
                {
                    Err(disabled_backend_error(Backend::C))
                }
            } else {
                #[cfg(feature = "backend-cranelift")]
                {
                    Ok(Backend::Cranelift)
                }
                #[cfg(not(feature = "backend-cranelift"))]
                {
                    Err(disabled_backend_error(Backend::Cranelift))
                }
            }
        }
        Backend::Llvm => {
            if options.sanitizer.is_enabled() {
                #[cfg(feature = "backend-c")]
                {
                    Ok(Backend::C)
                }
                #[cfg(not(feature = "backend-c"))]
                {
                    Err(disabled_backend_error(Backend::C))
                }
            } else {
                #[cfg(feature = "backend-llvm")]
                {
                    Ok(Backend::Llvm)
                }
                #[cfg(not(feature = "backend-llvm"))]
                {
                    Err(disabled_backend_error(Backend::Llvm))
                }
            }
        }
        Backend::C => {
            #[cfg(feature = "backend-c")]
            {
                Ok(Backend::C)
            }
            #[cfg(not(feature = "backend-c"))]
            {
                Err(disabled_backend_error(Backend::C))
            }
        }
        Backend::Auto => {
            if options.sanitizer.is_enabled() {
                #[cfg(feature = "backend-c")]
                {
                    return Ok(Backend::C);
                }
                #[cfg(not(feature = "backend-c"))]
                {
                    return Err(disabled_backend_error(Backend::C));
                }
            }
            let requires_llvm = program_requires_llvm(mir, &options.target);
            if requires_llvm || options.opt_level >= 3 {
                #[cfg(feature = "backend-llvm")]
                {
                    return Ok(Backend::Llvm);
                }
                #[cfg(not(feature = "backend-llvm"))]
                {
                    if requires_llvm {
                        return Err(disabled_backend_error(Backend::Llvm));
                    }
                    #[cfg(feature = "backend-c")]
                    {
                        return Ok(Backend::C);
                    }
                    #[cfg(all(not(feature = "backend-c"), feature = "backend-cranelift"))]
                    {
                        return Ok(Backend::Cranelift);
                    }
                    #[cfg(not(any(feature = "backend-c", feature = "backend-cranelift")))]
                    {
                        return Err(disabled_backend_error(Backend::Llvm));
                    }
                }
            }
            if uses_c_runtime_intrinsics(mir) {
                #[cfg(feature = "backend-c")]
                {
                    return Ok(Backend::C);
                }
                #[cfg(not(feature = "backend-c"))]
                {
                    return Err(disabled_backend_error(Backend::C));
                }
            }
            if options.opt_level == 0 {
                #[cfg(feature = "backend-native")]
                if options.link_options.is_empty()
                    && x86_64_backend::is_supported_target_arch_os(arch, os)
                    && x86_64_backend::supports_program_mir(mir)
                {
                    return Ok(Backend::Native);
                }
                #[cfg(feature = "backend-cranelift")]
                {
                    return Ok(Backend::Cranelift);
                }
                #[cfg(all(not(feature = "backend-cranelift"), feature = "backend-c"))]
                {
                    return Ok(Backend::C);
                }
                #[cfg(all(
                    not(feature = "backend-cranelift"),
                    not(feature = "backend-c"),
                    feature = "backend-llvm"
                ))]
                {
                    return Ok(Backend::Llvm);
                }
                #[cfg(not(any(
                    feature = "backend-cranelift",
                    feature = "backend-c",
                    feature = "backend-llvm"
                )))]
                {
                    return Err(disabled_backend_error(Backend::Auto));
                }
            }
            #[cfg(feature = "backend-c")]
            {
                Ok(Backend::C)
            }
            #[cfg(all(not(feature = "backend-c"), feature = "backend-llvm"))]
            {
                Ok(Backend::Llvm)
            }
            #[cfg(all(
                not(feature = "backend-c"),
                not(feature = "backend-llvm"),
                feature = "backend-cranelift"
            ))]
            {
                Ok(Backend::Cranelift)
            }
            #[cfg(not(any(
                feature = "backend-c",
                feature = "backend-llvm",
                feature = "backend-cranelift"
            )))]
            {
                Err(disabled_backend_error(Backend::Auto))
            }
        }
    }
}

pub fn compile_to_executable(
    mir: &MirProgram,
    output_path: &Path,
    options: CodegenOptions,
) -> Result<CodegenResult, Diagnostic> {
    // Always validate an explicit linker override upfront (even if Backend::Native is selected)
    // so invalid `--linker` or `ICHOR_LINKER` values consistently fail with E0436.
    let explicit_resolved = if let Some(ref spec) = options.linker {
        Some(resolve_linker(Some(spec.as_str()))?)
    } else {
        None
    };

    let chosen = select_backend_for_target(
        mir,
        &options,
        std::env::consts::ARCH,
        std::env::consts::OS,
    )?;

    let overflow_checks = options.overflow_checks_enabled();
    let _ = (&explicit_resolved, output_path, overflow_checks);

    match chosen {
        Backend::Native => {
            #[cfg(feature = "backend-native")]
            {
                if program_uses_eco_intrinsics(mir) {
                    let resolved = match explicit_resolved {
                        Some(r) => r,
                        None => resolve_linker(None)?,
                    };
                    emit_fallback_warning_once(&resolved);
                    let (codegen_us, link_us) = x86_64_backend::compile_native_with_eco(
                        mir,
                        output_path,
                        overflow_checks,
                        &resolved,
                        options.sanitizer,
                    )?;
                    Ok(CodegenResult {
                        backend: Backend::Native,
                        codegen_us,
                        link_us,
                        linker_used: Some(resolved.display_name),
                        linker_warning: resolved.fallback_warning,
                    })
                } else {
                    let t = Instant::now();
                    x86_64_backend::compile_elf64_with_options(mir, output_path, overflow_checks)?;
                    Ok(CodegenResult {
                        backend: Backend::Native,
                        codegen_us: t.elapsed().as_micros(),
                        link_us: 0,
                        linker_used: Some("native-elf64".to_string()),
                        linker_warning: None,
                    })
                }
            }
            #[cfg(not(feature = "backend-native"))]
            {
                Err(disabled_backend_error(Backend::Native))
            }
        }
        Backend::Cranelift => {
            #[cfg(feature = "backend-cranelift")]
            {
                let resolved = match explicit_resolved {
                    Some(r) => r,
                    None => resolve_linker(None)?,
                };
                emit_fallback_warning_once(&resolved);
                let (codegen_us, link_us) =
                    cranelift_backend::compile_via_cranelift_with_link_options(
                        mir,
                        output_path,
                        options.opt_level,
                        overflow_checks,
                        &resolved,
                        &options.link_options,
                        options.sanitizer,
                    )?;
                Ok(CodegenResult {
                    backend: Backend::Cranelift,
                    codegen_us,
                    link_us,
                    linker_used: Some(resolved.display_name),
                    linker_warning: resolved.fallback_warning,
                })
            }
            #[cfg(not(feature = "backend-cranelift"))]
            {
                Err(disabled_backend_error(Backend::Cranelift))
            }
        }
        Backend::Llvm => {
            #[cfg(feature = "backend-llvm")]
            {
                let resolved = match explicit_resolved {
                    Some(r) => r,
                    None => resolve_linker(None)?,
                };
                emit_fallback_warning_once(&resolved);
                let (codegen_us, link_us) = llvm_backend::compile_via_llvm_with_link_options(
                    mir,
                    output_path,
                    options.opt_level,
                    overflow_checks,
                    options.lto,
                    &options.pgo,
                    &options.target,
                    &resolved,
                    options.codegen_units,
                    options.thinlto_cache_dir.as_deref(),
                    &options.link_options,
                    options.sanitizer,
                )?;
                Ok(CodegenResult {
                    backend: Backend::Llvm,
                    codegen_us,
                    link_us,
                    linker_used: Some(resolved.display_name),
                    linker_warning: resolved.fallback_warning,
                })
            }
            #[cfg(not(feature = "backend-llvm"))]
            {
                Err(disabled_backend_error(Backend::Llvm))
            }
        }
        Backend::C => {
            #[cfg(feature = "backend-c")]
            {
                let resolved = match explicit_resolved {
                    Some(r) => r,
                    None => resolve_linker(None)?,
                };
                emit_fallback_warning_once(&resolved);
                let (codegen_us, link_us) = c_backend::compile_via_c_with_link_options(
                    mir,
                    output_path,
                    options.opt_level,
                    overflow_checks,
                    &options.target,
                    &resolved,
                    options.sanitizer,
                    options.codegen_units,
                    &options.link_options,
                )?;
                Ok(CodegenResult {
                    backend: Backend::C,
                    codegen_us,
                    link_us,
                    linker_used: Some(resolved.display_name),
                    linker_warning: resolved.fallback_warning,
                })
            }
            #[cfg(not(feature = "backend-c"))]
            {
                Err(disabled_backend_error(Backend::C))
            }
        }
        Backend::Auto => Err(Diagnostic::error(
            "E0400",
            "internal backend selection error",
            Span::dummy(),
        )),
    }
}

fn type_needs_c_backend(ty: &Type) -> bool {
    match ty {
        Type::RawPtr { .. }
        | Type::Str
        | Type::FnPtr { .. }
        | Type::Closure { .. } => true,
        Type::Struct(n) if Type::is_lock_guard_struct(n) => true,
        Type::Ref { inner, .. }
        | Type::Box(inner)
        | Type::Array { elem: inner, .. } => type_needs_c_backend(inner),
        _ => false,
    }
}

/// Returns `true` if `mir` requires C runtime intrinsics (`extern`, `static`, `RawPtr`, `mem_*`, `sys_*`, etc.).
pub fn mir_uses_c_runtime_intrinsics(mir: &MirProgram) -> bool {
    uses_c_runtime_intrinsics(mir)
}

fn uses_c_runtime_intrinsics(mir: &MirProgram) -> bool {
    if !mir.extern_fns.is_empty() || !mir.statics.is_empty() {
        return true;
    }
    for s in &mir.structs {
        for (_, fty) in &s.fields {
            if type_needs_c_backend(fty) {
                return true;
            }
        }
    }
    for func in &mir.functions {
        if type_needs_c_backend(&func.return_type) {
            return true;
        }
        for l in &func.locals {
            if type_needs_c_backend(&l.ty) {
                return true;
            }
        }
        for bb in &func.blocks {
            for stmt in &bb.stmts {
                match stmt {
                    ichor_mir::MirStmt::CallIndirect { .. } => return true,
                    ichor_mir::MirStmt::Call { callee, args, .. } => {
                        if callee.starts_with("mem_")
                            || callee.starts_with("sys_")
                            || callee.starts_with("sync_")
                            || callee.starts_with("task_rt_")
                            || callee.starts_with("__ichor_fn_addr_")
                            || callee.starts_with("rt_")
                            || callee.starts_with("str_")
                            || callee == "print_str"
                            || callee == "println_str"
                            || args.iter().any(|a| {
                                matches!(
                                    a,
                                    ichor_mir::Operand::ConstStr(_)
                                        | ichor_mir::Operand::ConstCStr(_)
                                )
                            })
                        {
                            return true;
                        }
                    }
                    ichor_mir::MirStmt::Assign(
                        _,
                        ichor_mir::Rvalue::Use(
                            ichor_mir::Operand::ConstStr(_) | ichor_mir::Operand::ConstCStr(_),
                        ),
                    ) => {
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codegen_options_default_uses_opt0_and_auto_backend() {
        let opts = CodegenOptions::default();
        assert_eq!(opts.backend, Backend::Auto);
        assert_eq!(opts.opt_level, 0);
    }

    #[test]
    fn eco_only_mir_does_not_force_c_backend_fallback() {
        let mir = MirProgram {
            structs: Vec::new(),
            layouts: std::collections::HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![ichor_mir::MirFunction {
                name: "main".to_string(),
                params: Vec::new(),
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![ichor_mir::LocalDecl {
                    id: 0,
                    name: "_ret".to_string(),
                    ty: Type::I64,
                    alias: ichor_mir::AliasMeta::default(),
                }],
                blocks: vec![ichor_mir::BasicBlock {
                    id: 0,
                    stmts: vec![ichor_mir::MirStmt::Call {
                        dest: Some(0),
                        callee: "eco_gpu_backend_kind".to_string(),
                        args: Vec::new(),
                    }],
                    terminator: ichor_mir::Terminator::Return(Some(
                        ichor_mir::Operand::Copy(ichor_mir::Place::Local(0)),
                    )),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            }],
        };
        assert!(program_uses_eco_intrinsics(&mir));
        assert!(
            !mir_uses_c_runtime_intrinsics(&mir),
            "eco_* calls must not trigger silent fallback to Backend::C"
        );
    }

    fn simple_i64_mir() -> MirProgram {
        MirProgram {
            structs: Vec::new(),
            layouts: std::collections::HashMap::new(),
            extern_fns: Vec::new(),
            statics: Vec::new(),
            functions: vec![ichor_mir::MirFunction {
                name: "main".to_string(),
                params: Vec::new(),
                return_type: Type::I64,
                multiversion: None,
                fast_math: false,
                locals: vec![ichor_mir::LocalDecl {
                    id: 0,
                    name: "_ret".to_string(),
                    ty: Type::I64,
                    alias: ichor_mir::AliasMeta::default(),
                }],
                blocks: vec![ichor_mir::BasicBlock {
                    id: 0,
                    stmts: vec![ichor_mir::MirStmt::Assign(
                        ichor_mir::Place::Local(0),
                        ichor_mir::Rvalue::Use(ichor_mir::Operand::ConstInt(42, Type::I64)),
                    )],
                    terminator: ichor_mir::Terminator::Return(Some(
                        ichor_mir::Operand::Copy(ichor_mir::Place::Local(0)),
                    )),
                    is_loop_header: false,
                    loop_latch_target: None,
                }],
            }],
        }
    }

    #[cfg(feature = "backend-native")]
    #[test]
    fn native_backend_rejects_unsupported_targets_with_e0400() {
        let mir = simple_i64_mir();
        let opts = CodegenOptions {
            backend: Backend::Native,
            ..CodegenOptions::default()
        };

        for (arch, os) in [
            ("aarch64", "linux"),
            ("aarch64", "android"),
            ("x86_64", "macos"),
            ("x86_64", "windows"),
        ] {
            let err = select_backend_for_target(&mir, &opts, arch, os)
                .expect_err("Backend::Native must fail on unsupported target");
            assert_eq!(err.code, "E0400");
            assert!(
                err.message.contains("x86_64") && err.message.contains("Linux"),
                "unexpected message for {}-{}: {}",
                arch,
                os,
                err.message
            );
            assert!(err.message.contains("--backend=auto"));
            assert!(err.message.contains("--backend=cranelift"));
            assert!(err.message.contains("--backend=llvm"));
            assert!(err.message.contains("--backend=c"));
        }

        assert_eq!(
            select_backend_for_target(&mir, &opts, "x86_64", "linux").unwrap(),
            Backend::Native
        );
    }

    #[cfg(all(feature = "backend-native", feature = "backend-cranelift"))]
    #[test]
    fn auto_backend_falls_back_to_cranelift_on_non_x86_64_linux() {
        let mir = simple_i64_mir();
        let opts = CodegenOptions {
            backend: Backend::Auto,
            opt_level: 0,
            ..CodegenOptions::default()
        };

        assert_eq!(
            select_backend_for_target(&mir, &opts, "x86_64", "linux").unwrap(),
            Backend::Native
        );
        for (arch, os) in [
            ("aarch64", "linux"),
            ("aarch64", "android"),
            ("x86_64", "macos"),
            ("aarch64", "macos"),
            ("x86_64", "windows"),
        ] {
            assert_eq!(
                select_backend_for_target(&mir, &opts, arch, os).unwrap(),
                Backend::Cranelift,
                "expected Auto fallback to Cranelift on {}-{}",
                arch,
                os
            );
        }
    }

    #[test]
    fn target_arch_triple_and_cpu_flags_cover_linux_and_macos_multi_arch() {
        assert_eq!(TargetArch::from_arch("x86_64"), TargetArch::X86_64);
        assert_eq!(TargetArch::from_arch("amd64"), TargetArch::X86_64);
        assert_eq!(TargetArch::from_arch("aarch64"), TargetArch::Aarch64);
        assert_eq!(TargetArch::from_arch("arm64"), TargetArch::Aarch64);

        assert_eq!(target_triple_for("x86_64", "linux"), "x86_64-pc-linux-gnu");
        assert_eq!(
            target_triple_for("aarch64", "linux"),
            "aarch64-unknown-linux-gnu"
        );
        assert_eq!(target_triple_for("x86_64", "macos"), "x86_64-apple-darwin");
        assert_eq!(
            target_triple_for("aarch64", "macos"),
            "aarch64-apple-darwin"
        );

        assert_eq!(
            target_cpu_compiler_flag_for_arch("x86_64", "native"),
            "-march=native"
        );
        assert_eq!(
            target_cpu_compiler_flag_for_arch("aarch64", "native"),
            "-mcpu=native"
        );
        assert_eq!(
            target_cpu_compiler_flag_for_arch("arm64", "apple-m1"),
            "-mcpu=apple-m1"
        );

        assert_eq!(parse_target_feature("+neon").unwrap(), (true, "neon", ""));
        assert_eq!(
            parse_target_feature("+dotprod").unwrap(),
            (true, "dotprod", "")
        );
        assert_eq!(
            parse_target_feature("+avx2").unwrap(),
            (true, "avx2", "avx2")
        );
    }

    #[cfg(feature = "backend-llvm")]
    #[test]
    fn auto_backend_selects_llvm_for_release_across_all_supported_targets() {
        let mir = simple_i64_mir();
        let release_opts = CodegenOptions {
            backend: Backend::Auto,
            opt_level: 3,
            ..CodegenOptions::default()
        };
        for (arch, os) in [
            ("x86_64", "linux"),
            ("aarch64", "linux"),
            ("x86_64", "macos"),
            ("aarch64", "macos"),
        ] {
            assert_eq!(
                select_backend_for_target(&mir, &release_opts, arch, os).unwrap(),
                Backend::Llvm,
                "expected Auto -O3 to select Llvm on {}-{}",
                arch,
                os
            );
        }
    }

    #[cfg(feature = "backend-native")]
    #[test]
    fn native_backend_option_and_x86_64_errors_use_dedicated_codes() {
        let mir = simple_i64_mir();
        let san_opts = CodegenOptions {
            backend: Backend::Native,
            sanitizer: SanitizerMode::Address,
            ..CodegenOptions::default()
        };
        let san_err = select_backend_for_target(&mir, &san_opts, "x86_64", "linux")
            .expect_err("native backend must reject sanitizer");
        assert_eq!(san_err.code, "E0414");

        let mut link_opts = CodegenOptions {
            backend: Backend::Native,
            ..CodegenOptions::default()
        };
        link_opts.link_options.libs.push("m".into());
        let link_err = select_backend_for_target(&mir, &link_opts, "x86_64", "linux")
            .expect_err("native backend must reject external link flags");
        assert_eq!(link_err.code, "E0415");

        let missing_main_link_err = x86_64_backend::link_module_artifacts(&[])
            .expect_err("linking without a main artifact must fail");
        assert_eq!(missing_main_link_err.code, "E0416");

        let mut no_main = simple_i64_mir();
        no_main.functions.clear();
        let emit_err = x86_64_backend::emit_elf64_bytes(&no_main)
            .expect_err("emitting without main must fail");
        #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
        assert_eq!(emit_err.code, "E0416");
        #[cfg(not(all(target_arch = "x86_64", target_os = "linux")))]
        assert_eq!(emit_err.code, "E0400");
    }

    #[test]
    fn disabled_backend_error_reports_clear_e0400_diagnostic() {
        let err = disabled_backend_error(Backend::Cranelift);
        assert_eq!(err.code, "E0400");
        assert!(err.message.contains("cranelift"));
        assert!(err.message.contains("backend-cranelift"));
    }

    #[cfg(not(feature = "backend-cranelift"))]
    #[test]
    fn disabled_cranelift_backend_returns_e0400_at_runtime() {
        let mir = simple_i64_mir();
        let opts = CodegenOptions {
            backend: Backend::Cranelift,
            ..CodegenOptions::default()
        };
        let err = select_backend_for_target(&mir, &opts, "x86_64", "linux")
            .expect_err("disabled Cranelift backend must fail with E0400");
        assert_eq!(err.code, "E0400");
        assert!(err.message.contains("backend-cranelift"));
        let clif_err = emit_clif_ir(&mir, 0).expect_err("emit_clif_ir must fail when disabled");
        assert_eq!(clif_err.code, "E0400");
    }

    #[cfg(not(feature = "backend-native"))]
    #[test]
    fn disabled_native_backend_returns_e0400_at_runtime() {
        let mir = simple_i64_mir();
        let opts = CodegenOptions {
            backend: Backend::Native,
            ..CodegenOptions::default()
        };
        let err = select_backend_for_target(&mir, &opts, "x86_64", "linux")
            .expect_err("disabled Native backend must fail with E0400");
        assert_eq!(err.code, "E0400");
        assert!(err.message.contains("backend-native"));
    }

    #[cfg(not(feature = "backend-llvm"))]
    #[test]
    fn disabled_llvm_backend_returns_e0400_at_runtime() {
        let mir = simple_i64_mir();
        let opts = CodegenOptions {
            backend: Backend::Llvm,
            ..CodegenOptions::default()
        };
        let err = select_backend_for_target(&mir, &opts, "x86_64", "linux")
            .expect_err("disabled LLVM backend must fail with E0400");
        assert_eq!(err.code, "E0400");
        assert!(err.message.contains("backend-llvm"));
    }

    #[cfg(not(feature = "backend-c"))]
    #[test]
    fn disabled_c_backend_returns_e0400_at_runtime() {
        let mir = simple_i64_mir();
        let opts = CodegenOptions {
            backend: Backend::C,
            ..CodegenOptions::default()
        };
        let err = select_backend_for_target(&mir, &opts, "x86_64", "linux")
            .expect_err("disabled C backend must fail with E0400");
        assert_eq!(err.code, "E0400");
        assert!(err.message.contains("backend-c"));
    }
}
