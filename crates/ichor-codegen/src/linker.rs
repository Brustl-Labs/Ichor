//! Target-platform-aware fast linker discovery, override validation, and flag construction.
//!
//! Priority order on Linux:
//!   1. `mold`
//!   2. `ld.lld` / `lld`
//!   3. `ld.gold`
//!   4. `ld.bfd` (with one-time performance fallback warning)
//!
//! Separate platform adapters handle macOS (`ld-prime`, `ld64.lld`, `ld`) and
//! Windows (`lld-link`, `link.exe`) defaults without forwarding unsupported flags.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ichor_span::{Diagnostic, Span};

/// Environment variable that overrides automatic linker discovery.
pub const LINKER_ENV_VAR: &str = "ICHOR_LINKER";

static BFD_FALLBACK_WARNED: AtomicBool = AtomicBool::new(false);

/// Target operating system family used to select the platform linker adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    Linux,
    MacOs,
    Windows,
    Other,
}

impl TargetPlatform {
    /// Returns the compile-time host target platform.
    pub fn host() -> Self {
        Self::from_os(std::env::consts::OS)
    }

    /// Parses a Rust `std::env::consts::OS` (or common alias like `darwin`) into `TargetPlatform`.
    pub fn from_os(os: &str) -> Self {
        match os.trim().to_ascii_lowercase().as_str() {
            "linux" => Self::Linux,
            "macos" | "darwin" => Self::MacOs,
            "windows" => Self::Windows,
            _ => Self::Other,
        }
    }

    /// Returns the platform-specific system libraries required when linking `libichor_eco_rt.a`
    /// (`ichor_eco_rt.lib` on Windows).
    ///
    /// - Linux: `-ldl`, `-lm`
    /// - macOS: `-lm` (`dlopen` is built into `libSystem`; `-ldl` is omitted)
    /// - Windows: `ws2_32.lib` for MSVC/`lld-link`, or `-lws2_32` for GNU/MinGW linkers (never `-ldl`)
    /// - Other POSIX: `-ldl`, `-lm`
    pub fn eco_link_flags(self, linker_kind: Option<&LinkerKind>) -> Vec<String> {
        match self {
            Self::Linux => vec!["-ldl".to_string(), "-lm".to_string()],
            Self::MacOs => vec!["-lm".to_string()],
            Self::Windows => match linker_kind {
                Some(LinkerKind::MsvcLink | LinkerKind::Lld) | None => {
                    vec!["ws2_32.lib".to_string()]
                }
                Some(_) => vec!["-lws2_32".to_string()],
            },
            Self::Other => vec!["-ldl".to_string(), "-lm".to_string()],
        }
    }
}

/// Canonical linker implementation recognized by the Ichor driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkerKind {
    Mold,
    Lld,
    Gold,
    Bfd,
    LdPrime,
    Ld64,
    MsvcLink,
    Custom(String),
}

impl LinkerKind {
    /// Canonical human-readable linker name used in `--timings` and diagnostics.
    pub fn display_name(&self) -> &str {
        match self {
            Self::Mold => "mold",
            Self::Lld => "lld",
            Self::Gold => "ld.gold",
            Self::Bfd => "ld.bfd",
            Self::LdPrime => "ld-prime",
            Self::Ld64 => "ld",
            Self::MsvcLink => "link.exe",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Short `-fuse-ld=<name>` identifier when supported by C compiler drivers.
    pub fn fuse_ld_name(&self) -> Option<&str> {
        match self {
            Self::Mold => Some("mold"),
            Self::Lld => Some("lld"),
            Self::Gold => Some("gold"),
            Self::Bfd => Some("bfd"),
            Self::LdPrime => Some("ld-prime"),
            Self::Ld64 | Self::MsvcLink | Self::Custom(_) => None,
        }
    }
}

/// Fully resolved linker selection produced by discovery or explicit override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLinker {
    pub kind: LinkerKind,
    pub display_name: String,
    pub executable_path: PathBuf,
    pub platform: TargetPlatform,
    pub is_explicit: bool,
    pub is_explicit_path: bool,
    pub fallback_warning: Option<String>,
}

impl ResolvedLinker {
    /// Builds the linker selection and performance/parallelism flags to pass to a C/LLVM
    /// compiler driver (`clang`, `cc`, `gcc`).
    ///
    /// Never emits flags unsupported by the selected linker or target platform (for example,
    /// `--threads` is never passed to `ld.bfd`, Apple `ld-prime`, or unknown custom linkers).
    pub fn build_driver_link_args(&self, driver: &str, threads: usize) -> Vec<String> {
        let mut args = Vec::new();
        let thread_count = threads.max(1);
        let driver_name = Path::new(driver)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(driver);
        let is_clang = driver_name.starts_with("clang");

        match self.platform {
            TargetPlatform::Linux => {
                // Linker selection flag
                if self.is_explicit && is_clang && self.executable_path.is_absolute() {
                    args.push(format!("--ld-path={}", self.executable_path.display()));
                } else if let Some(fuse_name) = self.kind.fuse_ld_name() {
                    args.push(format!("-fuse-ld={}", fuse_name));
                } else if is_clang {
                    args.push(format!("--ld-path={}", self.executable_path.display()));
                } else {
                    args.push(format!("-fuse-ld={}", self.executable_path.display()));
                }

                // Safe per-linker parallelism / performance flags
                match &self.kind {
                    LinkerKind::Mold => {
                        args.push(format!("-Wl,--threads={}", thread_count));
                    }
                    LinkerKind::Lld => {
                        args.push(format!("-Wl,--threads={}", thread_count));
                    }
                    LinkerKind::Gold => {
                        args.push("-Wl,--threads".to_string());
                        args.push(format!("-Wl,--thread-count={}", thread_count));
                    }
                    LinkerKind::Bfd | LinkerKind::Custom(_) => {
                        // Do NOT pass --threads: ld.bfd rejects it and custom linkers may not support it.
                    }
                    LinkerKind::LdPrime | LinkerKind::Ld64 | LinkerKind::MsvcLink => {}
                }
            }
            TargetPlatform::MacOs => {
                // Separate macOS platform adapter: never pass GNU --threads to Apple ld/ld-prime.
                match &self.kind {
                    LinkerKind::LdPrime => {
                        args.push("-Wl,-ld_new".to_string());
                    }
                    LinkerKind::Lld => {
                        if self.is_explicit && is_clang && self.executable_path.is_absolute() {
                            args.push(format!("--ld-path={}", self.executable_path.display()));
                        } else {
                            args.push("-fuse-ld=lld".to_string());
                        }
                        args.push(format!("-Wl,--threads={}", thread_count));
                    }
                    LinkerKind::Ld64 => {}
                    LinkerKind::Custom(_) if is_clang => {
                        args.push(format!("--ld-path={}", self.executable_path.display()));
                    }
                    _ => {}
                }
            }
            TargetPlatform::Windows => {
                // Separate Windows platform adapter: use MSVC/lld-link flag syntax.
                match &self.kind {
                    LinkerKind::Lld => {
                        args.push("-fuse-ld=lld".to_string());
                        args.push(format!("-Wl,/threads:{}", thread_count));
                    }
                    LinkerKind::MsvcLink => {}
                    LinkerKind::Custom(_) if is_clang => {
                        args.push(format!("--ld-path={}", self.executable_path.display()));
                    }
                    _ => {}
                }
            }
            TargetPlatform::Other => {
                if let Some(fuse_name) = self.kind.fuse_ld_name() {
                    args.push(format!("-fuse-ld={}", fuse_name));
                }
            }
        }

        args
    }

    /// Builds linker-compatible ThinLTO parallelism and cache directory flags.
    ///
    /// Emits `-Wl,--thinlto-jobs=<threads>` and `-Wl,--thinlto-cache-dir=<dir>` for
    /// supported linkers (`LLD`, `Mold`) and omits them for unsupported linkers
    /// (`ld.bfd`, `ld.gold`, `Custom`, Apple `ld-prime`/`ld64`, MSVC `link.exe`).
    pub fn build_thinlto_link_args(
        &self,
        threads: usize,
        cache_dir: Option<&Path>,
    ) -> Vec<String> {
        let mut args = Vec::new();
        let thread_count = threads.max(1);

        match (&self.platform, &self.kind) {
            (TargetPlatform::Linux, LinkerKind::Lld | LinkerKind::Mold) => {
                args.push(format!("-Wl,--thinlto-jobs={}", thread_count));
                if let Some(dir) = cache_dir {
                    args.push(format!("-Wl,--thinlto-cache-dir={}", dir.display()));
                }
            }
            (TargetPlatform::MacOs, LinkerKind::Lld) => {
                // Mach-O ld64.lld supports --thinlto-jobs and Mach-O -cache_path_lto <dir>.
                args.push(format!("-Wl,--thinlto-jobs={}", thread_count));
                if let Some(dir) = cache_dir {
                    args.push(format!("-Wl,-cache_path_lto,{}", dir.display()));
                }
            }
            (TargetPlatform::Windows, LinkerKind::Lld) => {
                args.push(format!("-Wl,/opt:lldltojobs={}", thread_count));
                if let Some(dir) = cache_dir {
                    args.push(format!("-Wl,/lldltocache:{}", dir.display()));
                }
            }
            _ => {
                // Omit ThinLTO linker flags for unsupported linkers (ld.bfd, ld.gold, Custom, Apple ld64/ld-prime, etc.).
            }
        }

        args
    }

    /// Returns the platform-specific system library flags required when linking
    /// the cached ecosystem static library (`libichor_eco_rt.a` / `ichor_eco_rt.lib`).
    pub fn build_eco_link_args(&self) -> Vec<String> {
        self.platform.eco_link_flags(Some(&self.kind))
    }
}

/// Returns the default parallelism level for linker invocations.
pub fn default_link_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// Emits the one-time `ld.bfd` fallback performance warning to stderr (at most once per process).
pub fn emit_fallback_warning_once(resolved: &ResolvedLinker) {
    if let Some(warn) = &resolved.fallback_warning {
        if !BFD_FALLBACK_WARNED.swap(true, Ordering::Relaxed) {
            eprintln!("{}", warn);
        }
    }
}

/// Fast PATH-based lookup for an executable binary (avoids spawning `--version` subprocesses).
pub fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Returns `true` if `path` exists, is a regular file (or symlink to one), and is executable.
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Finds a C compiler driver (`clang`, `cc`, `gcc`) via fast `PATH` lookup.
/// Prefers `clang` for C compilation where consistent diagnostics and flags are desired.
pub fn find_c_driver() -> &'static str {
    for cc in ["clang", "cc", "gcc"] {
        if find_in_path(cc).is_some() {
            return cc;
        }
    }
    "cc"
}

/// Selects the fastest compatible C linker driver for `resolved`.
///
/// On Linux, `cc` / `gcc` has ~25-35ms lower process-startup latency than `clang`, which
/// matters significantly for sub-100ms debug builds. We prefer `cc` / `gcc` whenever the
/// resolved linker has a standard `-fuse-ld=<name>` alias and its corresponding `ld.<name>`
/// binary is present on `PATH`, and prefer `clang` when `--ld-path=<path>` is required
/// (explicit path overrides, custom linkers, or missing `ld.<name>` symlinks).
pub fn find_link_driver(resolved: &ResolvedLinker) -> &'static str {
    find_link_driver_with_lookup(resolved, find_in_path)
}

/// Testable core of `find_link_driver` accepting an injectable `PATH` lookup function.
pub fn find_link_driver_with_lookup<F>(resolved: &ResolvedLinker, path_lookup: F) -> &'static str
where
    F: Fn(&str) -> Option<PathBuf>,
{
    let prefer_clang = match resolved.platform {
        TargetPlatform::Linux => {
            if resolved.is_explicit_path || matches!(resolved.kind, LinkerKind::Custom(_)) {
                true
            } else {
                match resolved.kind {
                    LinkerKind::Mold => path_lookup("ld.mold").is_none(),
                    LinkerKind::Lld => path_lookup("ld.lld").is_none(),
                    LinkerKind::Gold | LinkerKind::Bfd => false,
                    _ => true,
                }
            }
        }
        _ => true,
    };

    let candidates: [&str; 3] = if prefer_clang {
        ["clang", "cc", "gcc"]
    } else {
        ["cc", "gcc", "clang"]
    };

    for cc in candidates {
        if path_lookup(cc).is_some() {
            return cc;
        }
    }
    "cc"
}

/// Resolves the linker for the current host platform, honoring an optional explicit override.
pub fn resolve_linker(override_spec: Option<&str>) -> Result<ResolvedLinker, Diagnostic> {
    discover_linker_with_lookup(
        TargetPlatform::host(),
        override_spec,
        find_in_path,
        is_executable_file,
    )
}

/// Classifies a linker binary name or path stem into a canonical `LinkerKind`.
fn classify_linker_name(name: &str) -> LinkerKind {
    let lower = name.to_ascii_lowercase();
    match lower.as_str() {
        "mold" | "ld.mold" => LinkerKind::Mold,
        "lld" | "ld.lld" | "ld64.lld" | "lld-link" | "lld-link.exe" => LinkerKind::Lld,
        "gold" | "ld.gold" => LinkerKind::Gold,
        "bfd" | "ld.bfd" => LinkerKind::Bfd,
        "ld-prime" => LinkerKind::LdPrime,
        "ld" => LinkerKind::Ld64,
        "link" | "link.exe" => LinkerKind::MsvcLink,
        _ => LinkerKind::Custom(name.to_string()),
    }
}

/// Candidate executable names to search in `PATH` for a named linker override on `platform`.
fn candidate_names_for_override(platform: TargetPlatform, spec: &str) -> Vec<&str> {
    match spec {
        "mold" | "ld.mold" => vec!["mold", "ld.mold"],
        "lld" => match platform {
            TargetPlatform::Linux => vec!["ld.lld", "lld"],
            TargetPlatform::MacOs => vec!["ld64.lld", "lld"],
            TargetPlatform::Windows => vec!["lld-link.exe", "lld-link"],
            TargetPlatform::Other => vec!["ld.lld", "lld"],
        },
        "ld.lld" => vec!["ld.lld"],
        "ld64.lld" => vec!["ld64.lld"],
        "lld-link" => vec!["lld-link.exe", "lld-link"],
        "gold" | "ld.gold" => vec!["ld.gold"],
        "bfd" | "ld.bfd" => vec!["ld.bfd"],
        "ld-prime" => vec!["ld-prime"],
        other => vec![other],
    }
}

fn looks_like_path(spec: &str) -> bool {
    spec.contains('/') || spec.contains('\\') || spec.starts_with('.')
}

/// Core target-platform-aware linker discovery and override resolution.
///
/// Accepts injectable `path_lookup` and `file_check` functions so all platform adapters,
/// priority combinations, and error paths can be deterministically unit tested.
pub fn discover_linker_with_lookup<F, P>(
    platform: TargetPlatform,
    override_spec: Option<&str>,
    path_lookup: F,
    file_check: P,
) -> Result<ResolvedLinker, Diagnostic>
where
    F: Fn(&str) -> Option<PathBuf>,
    P: Fn(&Path) -> bool,
{
    if let Some(raw_spec) = override_spec {
        let spec = raw_spec.trim();
        if spec.is_empty() {
            return Err(Diagnostic::error(
                "E0436",
                "invalid linker override: linker name or path cannot be empty (pass e.g. `--linker=mold`, `--linker=lld`, or `--linker=/path/to/ld`)",
                Span::dummy(),
            ));
        }

        if looks_like_path(spec) {
            let p = PathBuf::from(spec);
            if !file_check(&p) {
                return Err(Diagnostic::error(
                    "E0436",
                    format!(
                        "specified linker `{}` does not exist or is not executable",
                        spec
                    ),
                    Span::dummy(),
                ));
            }
            let file_name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(spec);
            let kind = classify_linker_name(file_name);
            let display_name = match &kind {
                LinkerKind::Custom(_) => spec.to_string(),
                _ => kind.display_name().to_string(),
            };
            return Ok(ResolvedLinker {
                kind,
                display_name,
                executable_path: p,
                platform,
                is_explicit: true,
                is_explicit_path: true,
                fallback_warning: None,
            });
        }

        let candidates = candidate_names_for_override(platform, spec);
        for cand in &candidates {
            if let Some(found_path) = path_lookup(cand) {
                let kind = classify_linker_name(spec);
                let display_name = match &kind {
                    LinkerKind::Custom(_) => spec.to_string(),
                    _ => kind.display_name().to_string(),
                };
                return Ok(ResolvedLinker {
                    kind,
                    display_name,
                    executable_path: found_path,
                    platform,
                    is_explicit: true,
                    is_explicit_path: false,
                    fallback_warning: None,
                });
            }
        }

        return Err(Diagnostic::error(
            "E0436",
            format!(
                "specified linker `{}` was not found in PATH (searched: {})",
                spec,
                candidates.join(", ")
            ),
            Span::dummy(),
        ));
    }

    match platform {
        TargetPlatform::Linux => discover_linux_linker(path_lookup),
        TargetPlatform::MacOs => discover_macos_linker(path_lookup),
        TargetPlatform::Windows => discover_windows_linker(path_lookup),
        TargetPlatform::Other => discover_fallback_linker(platform, path_lookup),
    }
}

/// Linux linker discovery priority: `mold` > `ld.lld`/`lld` > `ld.gold` > `ld.bfd` (warning).
fn discover_linux_linker<F>(path_lookup: F) -> Result<ResolvedLinker, Diagnostic>
where
    F: Fn(&str) -> Option<PathBuf>,
{
    if let Some(path) = path_lookup("mold") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::Mold,
            display_name: "mold".to_string(),
            executable_path: path,
            platform: TargetPlatform::Linux,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }

    for lld_bin in ["ld.lld", "lld"] {
        if let Some(path) = path_lookup(lld_bin) {
            return Ok(ResolvedLinker {
                kind: LinkerKind::Lld,
                display_name: "lld".to_string(),
                executable_path: path,
                platform: TargetPlatform::Linux,
                is_explicit: false,
                is_explicit_path: false,
                fallback_warning: None,
            });
        }
    }

    if let Some(path) = path_lookup("ld.gold") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::Gold,
            display_name: "ld.gold".to_string(),
            executable_path: path,
            platform: TargetPlatform::Linux,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }

    for bfd_bin in ["ld.bfd", "ld"] {
        if let Some(path) = path_lookup(bfd_bin) {
            return Ok(ResolvedLinker {
                kind: LinkerKind::Bfd,
                display_name: "ld.bfd".to_string(),
                executable_path: path,
                platform: TargetPlatform::Linux,
                is_explicit: false,
                is_explicit_path: false,
                fallback_warning: Some(
                    "warning: fast linker (`mold` or `lld`) not found; falling back to `ld.bfd` (install `mold` or `lld` for faster linking)"
                        .to_string(),
                ),
            });
        }
    }

    Err(Diagnostic::error(
        "E0436",
        "no compatible linker found in PATH on Linux (expected one of: mold, ld.lld, lld, ld.gold, ld.bfd)",
        Span::dummy(),
    ))
}

/// macOS platform adapter: `ld-prime` > `ld64.lld` > `ld`.
fn discover_macos_linker<F>(path_lookup: F) -> Result<ResolvedLinker, Diagnostic>
where
    F: Fn(&str) -> Option<PathBuf>,
{
    if let Some(path) = path_lookup("ld-prime") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::LdPrime,
            display_name: "ld-prime".to_string(),
            executable_path: path,
            platform: TargetPlatform::MacOs,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }
    if let Some(path) = path_lookup("ld64.lld") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::Lld,
            display_name: "lld".to_string(),
            executable_path: path,
            platform: TargetPlatform::MacOs,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }
    if let Some(path) = path_lookup("ld") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::Ld64,
            display_name: "ld".to_string(),
            executable_path: path,
            platform: TargetPlatform::MacOs,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }
    Err(Diagnostic::error(
        "E0436",
        "no compatible linker found in PATH on macOS (expected one of: ld-prime, ld64.lld, ld)",
        Span::dummy(),
    ))
}

/// Windows platform adapter: `lld-link` > `link.exe`.
fn discover_windows_linker<F>(path_lookup: F) -> Result<ResolvedLinker, Diagnostic>
where
    F: Fn(&str) -> Option<PathBuf>,
{
    for lld_bin in ["lld-link.exe", "lld-link"] {
        if let Some(path) = path_lookup(lld_bin) {
            return Ok(ResolvedLinker {
                kind: LinkerKind::Lld,
                display_name: "lld-link".to_string(),
                executable_path: path,
                platform: TargetPlatform::Windows,
                is_explicit: false,
                is_explicit_path: false,
                fallback_warning: None,
            });
        }
    }
    if let Some(path) = path_lookup("link.exe") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::MsvcLink,
            display_name: "link.exe".to_string(),
            executable_path: path,
            platform: TargetPlatform::Windows,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }
    Err(Diagnostic::error(
        "E0436",
        "no compatible linker found in PATH on Windows (expected one of: lld-link, link.exe)",
        Span::dummy(),
    ))
}

fn discover_fallback_linker<F>(
    platform: TargetPlatform,
    path_lookup: F,
) -> Result<ResolvedLinker, Diagnostic>
where
    F: Fn(&str) -> Option<PathBuf>,
{
    if let Some(path) = path_lookup("ld.lld") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::Lld,
            display_name: "lld".to_string(),
            executable_path: path,
            platform,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }
    if let Some(path) = path_lookup("ld") {
        return Ok(ResolvedLinker {
            kind: LinkerKind::Bfd,
            display_name: "ld".to_string(),
            executable_path: path,
            platform,
            is_explicit: false,
            is_explicit_path: false,
            fallback_warning: None,
        });
    }
    Err(Diagnostic::error(
        "E0436",
        "no compatible system linker found in PATH",
        Span::dummy(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock_lookup<'a>(available: &'a [&'a str]) -> impl Fn(&str) -> Option<PathBuf> + 'a {
        move |name: &str| {
            if available.contains(&name) {
                Some(PathBuf::from(format!("/usr/bin/{}", name)))
            } else {
                None
            }
        }
    }

    #[test]
    fn linux_priority_prefers_mold_when_all_present() {
        let res = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["mold", "ld.lld", "lld", "ld.gold", "ld.bfd"]),
            |_| false,
        )
        .expect("should resolve mold");
        assert_eq!(res.kind, LinkerKind::Mold);
        assert_eq!(res.display_name, "mold");
        assert!(res.fallback_warning.is_none());
    }

    #[test]
    fn linux_priority_selects_lld_when_mold_absent() {
        let res = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.lld", "ld.gold", "ld.bfd"]),
            |_| false,
        )
        .expect("should resolve ld.lld");
        assert_eq!(res.kind, LinkerKind::Lld);
        assert_eq!(res.display_name, "lld");
        assert_eq!(res.executable_path, PathBuf::from("/usr/bin/ld.lld"));
        assert!(res.fallback_warning.is_none());

        // Also works when only `lld` is present
        let res2 = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["lld", "ld.gold", "ld.bfd"]),
            |_| false,
        )
        .expect("should resolve lld");
        assert_eq!(res2.kind, LinkerKind::Lld);
        assert_eq!(res2.executable_path, PathBuf::from("/usr/bin/lld"));
        assert!(res2.fallback_warning.is_none());
    }

    #[test]
    fn linux_priority_selects_gold_when_mold_and_lld_absent() {
        let res = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.gold", "ld.bfd"]),
            |_| false,
        )
        .expect("should resolve ld.gold");
        assert_eq!(res.kind, LinkerKind::Gold);
        assert_eq!(res.display_name, "ld.gold");
        assert!(res.fallback_warning.is_none());
    }

    #[test]
    fn linux_priority_falls_back_to_bfd_with_single_line_warning() {
        let res = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.bfd"]),
            |_| false,
        )
        .expect("should resolve ld.bfd");
        assert_eq!(res.kind, LinkerKind::Bfd);
        assert_eq!(res.display_name, "ld.bfd");
        let warn = res
            .fallback_warning
            .as_deref()
            .expect("should emit ld.bfd fallback warning");
        assert!(!warn.contains('\n'), "warning must be single-line");
        assert!(warn.contains("mold") && warn.contains("lld"));
    }

    #[test]
    fn linux_error_when_no_linker_exists() {
        let err = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&[]),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err.code, "E0436");
    }

    #[test]
    fn explicit_override_by_name_and_path() {
        let res = discover_linker_with_lookup(
            TargetPlatform::Linux,
            Some("ld.bfd"),
            mock_lookup(&["mold", "ld.lld", "ld.bfd"]),
            |_| false,
        )
        .expect("explicit ld.bfd should override mold");
        assert_eq!(res.kind, LinkerKind::Bfd);
        assert!(res.is_explicit);
        assert!(
            res.fallback_warning.is_none(),
            "explicit ld.bfd override should not trigger fallback warning"
        );

        let res_path = discover_linker_with_lookup(
            TargetPlatform::Linux,
            Some("/opt/custom/bin/mold"),
            mock_lookup(&[]),
            |p| p == Path::new("/opt/custom/bin/mold"),
        )
        .expect("explicit path override should succeed");
        assert_eq!(res_path.kind, LinkerKind::Mold);
        assert_eq!(res_path.executable_path, PathBuf::from("/opt/custom/bin/mold"));
        assert!(res_path.is_explicit);
    }

    #[test]
    fn invalid_explicit_override_returns_clear_error() {
        let err_missing_name = discover_linker_with_lookup(
            TargetPlatform::Linux,
            Some("nonexistent-linker"),
            mock_lookup(&["ld.bfd"]),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err_missing_name.code, "E0436");
        assert!(err_missing_name.message.contains("nonexistent-linker"));

        let err_missing_path = discover_linker_with_lookup(
            TargetPlatform::Linux,
            Some("/does/not/exist/ld"),
            mock_lookup(&["ld.bfd"]),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err_missing_path.code, "E0436");
        assert!(err_missing_path.message.contains("/does/not/exist/ld"));

        let err_empty = discover_linker_with_lookup(
            TargetPlatform::Linux,
            Some("   "),
            mock_lookup(&["mold"]),
            |_| false,
        )
        .unwrap_err();
        assert_eq!(err_empty.code, "E0436");
    }

    #[test]
    fn driver_flags_are_safe_per_linker_and_platform() {
        let mold = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["mold"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            mold.build_driver_link_args("clang", 8),
            vec!["-fuse-ld=mold", "-Wl,--threads=8"]
        );

        let lld = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.lld"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            lld.build_driver_link_args("clang", 4),
            vec!["-fuse-ld=lld", "-Wl,--threads=4"]
        );

        let gold = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.gold"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            gold.build_driver_link_args("clang", 4),
            vec!["-fuse-ld=gold", "-Wl,--threads", "-Wl,--thread-count=4"]
        );

        let bfd = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.bfd"]),
            |_| false,
        )
        .unwrap();
        let bfd_args = bfd.build_driver_link_args("clang", 8);
        assert_eq!(bfd_args, vec!["-fuse-ld=bfd"]);
        assert!(
            !bfd_args.iter().any(|a| a.contains("thread")),
            "ld.bfd must never receive --threads flags"
        );
    }

    #[test]
    fn macos_and_windows_platform_adapters_use_native_defaults() {
        let mac = discover_linker_with_lookup(
            TargetPlatform::MacOs,
            None,
            mock_lookup(&["ld-prime", "ld"]),
            |_| false,
        )
        .expect("macOS should select ld-prime");
        assert_eq!(mac.kind, LinkerKind::LdPrime);
        let mac_args = mac.build_driver_link_args("clang", 8);
        assert_eq!(mac_args, vec!["-Wl,-ld_new"]);
        assert!(!mac_args.iter().any(|a| a.contains("--threads")));

        let win = discover_linker_with_lookup(
            TargetPlatform::Windows,
            None,
            mock_lookup(&["lld-link.exe", "link.exe"]),
            |_| false,
        )
        .expect("Windows should select lld-link");
        assert_eq!(win.kind, LinkerKind::Lld);
        assert_eq!(
            win.build_driver_link_args("clang", 8),
            vec!["-fuse-ld=lld", "-Wl,/threads:8"]
        );
    }

    #[test]
    fn link_driver_prefers_cc_for_standard_linux_linkers_and_clang_for_custom_paths() {
        let mold = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["mold", "ld.mold"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            find_link_driver_with_lookup(&mold, mock_lookup(&["cc", "clang", "ld.mold"])),
            "cc"
        );
        // Without ld.mold in PATH, fall back to preferring clang
        assert_eq!(
            find_link_driver_with_lookup(&mold, mock_lookup(&["cc", "clang", "mold"])),
            "clang"
        );

        let gold = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.gold"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            find_link_driver_with_lookup(&gold, mock_lookup(&["cc", "clang"])),
            "cc"
        );

        let explicit_path = discover_linker_with_lookup(
            TargetPlatform::Linux,
            Some("/opt/custom/bin/mold"),
            mock_lookup(&[]),
            |p| p == Path::new("/opt/custom/bin/mold"),
        )
        .unwrap();
        assert!(explicit_path.is_explicit_path);
        assert_eq!(
            find_link_driver_with_lookup(&explicit_path, mock_lookup(&["cc", "clang", "ld.mold"])),
            "clang"
        );
    }

    #[test]
    fn thinlto_flags_emitted_only_for_supported_linkers() {
        let cache = Path::new("/tmp/ichor-thinlto-test");

        let lld = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.lld"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            lld.build_thinlto_link_args(4, Some(cache)),
            vec![
                "-Wl,--thinlto-jobs=4",
                "-Wl,--thinlto-cache-dir=/tmp/ichor-thinlto-test"
            ]
        );
        assert_eq!(
            lld.build_thinlto_link_args(4, None),
            vec!["-Wl,--thinlto-jobs=4"]
        );

        let mold = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["mold"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            mold.build_thinlto_link_args(8, Some(cache)),
            vec![
                "-Wl,--thinlto-jobs=8",
                "-Wl,--thinlto-cache-dir=/tmp/ichor-thinlto-test"
            ]
        );

        let bfd = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.bfd"]),
            |_| false,
        )
        .unwrap();
        assert!(
            bfd.build_thinlto_link_args(8, Some(cache)).is_empty(),
            "ld.bfd must not receive ThinLTO flags"
        );

        let custom = ResolvedLinker {
            kind: LinkerKind::Custom("my-ld".to_string()),
            display_name: "my-ld".to_string(),
            executable_path: PathBuf::from("/usr/local/bin/my-ld"),
            platform: TargetPlatform::Linux,
            is_explicit: true,
            is_explicit_path: true,
            fallback_warning: None,
        };
        assert!(
            custom.build_thinlto_link_args(8, Some(cache)).is_empty(),
            "Custom linkers must not receive ThinLTO flags"
        );
    }

    #[test]
    fn eco_link_flags_match_target_platform_and_omit_ldl_on_windows_and_macos() {
        let linux_lld = discover_linker_with_lookup(
            TargetPlatform::Linux,
            None,
            mock_lookup(&["ld.lld"]),
            |_| false,
        )
        .unwrap();
        assert_eq!(
            linux_lld.build_eco_link_args(),
            vec!["-ldl".to_string(), "-lm".to_string()]
        );

        let macos_ld = discover_linker_with_lookup(
            TargetPlatform::MacOs,
            None,
            mock_lookup(&["ld-prime"]),
            |_| false,
        )
        .unwrap();
        let macos_flags = macos_ld.build_eco_link_args();
        assert_eq!(macos_flags, vec!["-lm".to_string()]);
        assert!(
            !macos_flags.iter().any(|f| f == "-ldl"),
            "macOS must not emit -ldl"
        );

        let win_lld = discover_linker_with_lookup(
            TargetPlatform::Windows,
            None,
            mock_lookup(&["lld-link.exe"]),
            |_| false,
        )
        .unwrap();
        let win_lld_flags = win_lld.build_eco_link_args();
        assert_eq!(win_lld_flags, vec!["ws2_32.lib".to_string()]);
        assert!(
            !win_lld_flags.iter().any(|f| f == "-ldl" || f == "-lm"),
            "Windows MSVC/lld-link must not emit POSIX -ldl or -lm"
        );

        let win_msvc = discover_linker_with_lookup(
            TargetPlatform::Windows,
            None,
            mock_lookup(&["link.exe"]),
            |_| false,
        )
        .unwrap();
        let win_msvc_flags = win_msvc.build_eco_link_args();
        assert_eq!(win_msvc_flags, vec!["ws2_32.lib".to_string()]);
        assert!(!win_msvc_flags.iter().any(|f| f == "-ldl"));

        let win_gnu_flags = TargetPlatform::Windows.eco_link_flags(Some(&LinkerKind::Bfd));
        assert_eq!(win_gnu_flags, vec!["-lws2_32".to_string()]);
        assert!(!win_gnu_flags.iter().any(|f| f == "-ldl"));
    }

    #[test]
    fn macos_ld64_and_ld64_lld_emit_macho_compatible_flags() {
        assert_eq!(TargetPlatform::from_os("linux"), TargetPlatform::Linux);
        assert_eq!(TargetPlatform::from_os("macos"), TargetPlatform::MacOs);
        assert_eq!(TargetPlatform::from_os("darwin"), TargetPlatform::MacOs);
        assert_eq!(TargetPlatform::from_os("windows"), TargetPlatform::Windows);

        let cache = Path::new("/tmp/ichor-macos-thinlto");

        let mac_ld64 = discover_linker_with_lookup(
            TargetPlatform::MacOs,
            None,
            mock_lookup(&["ld"]),
            |_| false,
        )
        .expect("macOS should fall back to Apple ld64");
        assert_eq!(mac_ld64.kind, LinkerKind::Ld64);
        assert!(
            mac_ld64.build_driver_link_args("clang", 8).is_empty(),
            "Apple ld64 must not receive GNU -fuse-ld or --threads flags"
        );
        assert!(
            mac_ld64.build_thinlto_link_args(8, Some(cache)).is_empty(),
            "Apple ld64 must not receive ELF --thinlto-cache-dir flags"
        );

        let mac_lld = discover_linker_with_lookup(
            TargetPlatform::MacOs,
            None,
            mock_lookup(&["ld64.lld", "ld"]),
            |_| false,
        )
        .expect("macOS should select ld64.lld when present");
        assert_eq!(mac_lld.kind, LinkerKind::Lld);
        let thinlto_args = mac_lld.build_thinlto_link_args(4, Some(cache));
        assert_eq!(
            thinlto_args,
            vec![
                "-Wl,--thinlto-jobs=4",
                "-Wl,-cache_path_lto,/tmp/ichor-macos-thinlto"
            ]
        );
        assert!(
            !thinlto_args.iter().any(|a| a.contains("--thinlto-cache-dir")),
            "macOS ld64.lld must use Mach-O -cache_path_lto instead of ELF --thinlto-cache-dir"
        );
    }
}
