pub mod checker;
pub mod pkg_ops;
pub mod registry;
pub mod semver;
pub mod sha256;
pub mod toml_parser;
pub mod toolchain;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ichor_span::{Diagnostic, Span};

use crate::registry::{
    fetch_git_dependency_with_pinned_rev, fetch_registry_dependency, fetch_registry_index_records,
    resolve_registry_versions, IndexVersionRecord, RegistryConstraint,
};
use crate::semver::looks_like_version_req;
use crate::sha256::sha256_directory;
use crate::toml_parser::{parse_toml, TomlValue};

pub use checker::{
    build_std_capability_summary, build_std_capability_summary_from_edges, check_item_capabilities,
    check_item_capabilities_with_summary, check_manifest_capability_grants,
    check_module_capability_summary, intrinsic_required_capability,
};
pub use pkg_ops::{
    pkg_add, pkg_audit, pkg_fetch, pkg_info, pkg_init, pkg_lock, pkg_login, pkg_publish,
    pkg_remove, pkg_update, pkg_why, AddOptions, PublishOptions,
};
pub use semver::{parse_pkg_spec, Version, VersionReq};
pub use sha256::{sha256_hex, Sha256};
pub use toolchain::{
    active_toolchain_version, toolchain_install, toolchain_pin, toolchain_show, toolchain_verify,
};

/// Canonical manifest filename.
pub const MANIFEST_FILENAME: &str = "ichor.toml";
/// Canonical lockfile filename.
pub const LOCKFILE_FILENAME: &str = "ichor.lock";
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

/// Locates the canonical trusted Ichor `std/` root strictly from `ICHOR_STD_PATH`,
/// executable-relative toolchain directories, or the compile-time `std/` root.
///
/// Unlike `locate_std_dir`, this NEVER searches local parent directories or `current_dir`,
/// preventing untrusted packages from spoofing `std::` modules.
pub fn locate_trusted_std_dir() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("ICHOR_STD_PATH") {
        if !env_path.is_empty() {
            let p = PathBuf::from(env_path);
            let candidate = if p.join("std").is_dir() {
                p.join("std")
            } else {
                p
            };
            if candidate.is_dir() {
                if let Ok(canon) = std::fs::canonicalize(&candidate) {
                    return Some(canon);
                }
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut cur = exe.parent();
        while let Some(d) = cur {
            let cand = d.join("std");
            if cand.is_dir() && cand.join("simd.ichor").is_file() {
                if let Ok(canon) = std::fs::canonicalize(&cand) {
                    return Some(canon);
                }
            }
            cur = d.parent();
        }
    }
    let compile_time_std = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("std");
    if compile_time_std.is_dir() {
        if let Ok(canon) = std::fs::canonicalize(&compile_time_std) {
            return Some(canon);
        }
    }
    None
}

/// Host capability categories gated by the default-deny manifest model.
/// Covers all 10 Blood-parity host capabilities (`.Fs`, `.Net`, `.Process`, `.Env`,
/// `.Stdio`, `.Tty`, `.Clock`, `.Random`, `.Db`, `.Scheduler`) plus low-level `Io`/`Sys`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostCapability {
    Fs,
    Net,
    Process,
    Env,
    Stdio,
    Tty,
    Clock,
    Random,
    Db,
    Scheduler,
    Io,
    Sys,
}

impl HostCapability {
    /// Parses both dotted PascalCase (`.Fs`, `.Net`, `.Scheduler`) and lowercase (`fs`, `net`, `scheduler`).
    pub fn parse(s: &str) -> Option<Self> {
        let norm = s.trim().strip_prefix('.').unwrap_or(s.trim()).to_ascii_lowercase();
        match norm.as_str() {
            "fs" => Some(Self::Fs),
            "net" => Some(Self::Net),
            "process" => Some(Self::Process),
            "env" => Some(Self::Env),
            "stdio" => Some(Self::Stdio),
            "tty" => Some(Self::Tty),
            "clock" => Some(Self::Clock),
            "random" => Some(Self::Random),
            "db" => Some(Self::Db),
            "scheduler" => Some(Self::Scheduler),
            "io" => Some(Self::Io),
            "sys" => Some(Self::Sys),
            _ => None,
        }
    }

    /// Lowercase canonical string (backward-compatible with existing manifests/lockfiles).
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fs => "fs",
            Self::Net => "net",
            Self::Process => "process",
            Self::Env => "env",
            Self::Stdio => "stdio",
            Self::Tty => "tty",
            Self::Clock => "clock",
            Self::Random => "random",
            Self::Db => "db",
            Self::Scheduler => "scheduler",
            Self::Io => "io",
            Self::Sys => "sys",
        }
    }

    /// Dotted PascalCase display name (`.Fs`, `.Net`, `.Process`, ...).
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Fs => ".Fs",
            Self::Net => ".Net",
            Self::Process => ".Process",
            Self::Env => ".Env",
            Self::Stdio => ".Stdio",
            Self::Tty => ".Tty",
            Self::Clock => ".Clock",
            Self::Random => ".Random",
            Self::Db => ".Db",
            Self::Scheduler => ".Scheduler",
            Self::Io => ".Io",
            Self::Sys => ".Sys",
        }
    }

    pub fn all() -> BTreeSet<Self> {
        [
            Self::Fs,
            Self::Net,
            Self::Process,
            Self::Env,
            Self::Stdio,
            Self::Tty,
            Self::Clock,
            Self::Random,
            Self::Db,
            Self::Scheduler,
            Self::Io,
            Self::Sys,
        ]
        .into_iter()
        .collect()
    }
}

/// Set of capabilities either requested by a package or granted by the root manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilitySet {
    pub allow_unsafe: bool,
    pub allow_ffi: bool,
    pub caps: BTreeSet<HostCapability>,
    pub test_caps: BTreeSet<HostCapability>,
    pub unsafe_span: Option<Span>,
    pub ffi_span: Option<Span>,
    pub cap_spans: BTreeMap<HostCapability, Span>,
    pub test_cap_spans: BTreeMap<HostCapability, Span>,
}

impl CapabilitySet {
    /// Default-deny empty capability set (used for all third-party packages).
    pub fn deny_all() -> Self {
        Self::default()
    }

    /// Unrestricted capability set (default for the root application package unless restricted).
    pub fn allow_all() -> Self {
        Self {
            allow_unsafe: true,
            allow_ffi: true,
            caps: HostCapability::all(),
            test_caps: HostCapability::all(),
            unsafe_span: None,
            ffi_span: None,
            cap_spans: BTreeMap::new(),
            test_cap_spans: BTreeMap::new(),
        }
    }

    pub fn union_with(&mut self, other: &CapabilitySet) {
        if other.allow_unsafe {
            self.allow_unsafe = true;
            if self.unsafe_span.is_none() {
                self.unsafe_span = other.unsafe_span;
            }
        }
        if other.allow_ffi {
            self.allow_ffi = true;
            if self.ffi_span.is_none() {
                self.ffi_span = other.ffi_span;
            }
        }
        for cap in &other.caps {
            self.caps.insert(*cap);
            if let Some(sp) = other.cap_spans.get(cap) {
                self.cap_spans.entry(*cap).or_insert(*sp);
            }
        }
        for cap in &other.test_caps {
            self.test_caps.insert(*cap);
            if let Some(sp) = other.test_cap_spans.get(cap) {
                self.test_cap_spans.entry(*cap).or_insert(*sp);
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.allow_unsafe && !self.allow_ffi && self.caps.is_empty() && self.test_caps.is_empty()
    }
}

/// A declared or auto-discovered build/run target (`[[bin]]`, `[[example]]`, `src/bin/*.ichor`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub name: String,
    pub path: PathBuf,
}

/// Parsed `[package]` section of `ichor.toml`.
#[derive(Debug, Clone)]
pub struct PackageSection {
    pub name: String,
    pub version: String,
    pub edition: Option<String>,
    pub entry: Option<PathBuf>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub authors: Vec<String>,
    /// Explicit `[[bin]]` targets declared in `ichor.toml`.
    pub bins: Vec<TargetSpec>,
    /// Explicit `[[example]]` targets declared in `ichor.toml`.
    pub examples: Vec<TargetSpec>,
    /// Explicit `[package]` / `[capabilities]` `unsafe` / `allow_unsafe` setting, if present.
    pub explicit_unsafe: Option<(bool, Span)>,
    /// Explicit `[package]` / `[capabilities]` `allow_ffi` setting, if present.
    pub explicit_ffi: Option<(bool, Span)>,
    /// Explicit `[package]` / `[capabilities]` `caps` / `runtime` setting, if present.
    pub explicit_caps: Option<(BTreeSet<HostCapability>, BTreeMap<HostCapability, Span>)>,
    /// Explicit `[package]` / `[capabilities]` `test_caps` / `test` setting, if present.
    pub explicit_test_caps: Option<(BTreeSet<HostCapability>, BTreeMap<HostCapability, Span>)>,
}

/// Parsed `[workspace]` section of `ichor.toml`.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceSection {
    pub members: Vec<String>,
    pub exclude: Vec<String>,
    pub resolver: Option<String>,
}

/// Parsed `[toolchain]` section of `ichor.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainSection {
    pub version: String,
    pub version_span: Span,
    pub channel: Option<String>,
    pub components: Vec<String>,
}

/// Parsed `[build]` section of `ichor.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildSection {
    pub linker: Option<String>,
}

/// Dependency source kind: local path, Git repository, or sparse registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySource {
    Path(PathBuf),
    Git {
        url: String,
        rev: Option<String>,
        tag: Option<String>,
        branch: Option<String>,
    },
    Registry {
        version_req: String,
        registry: Option<String>,
    },
}

/// A dependency entry under `[dependencies]` or `[dev-dependencies]` in `ichor.toml`.
#[derive(Debug, Clone)]
pub struct DependencySpec {
    pub name: String,
    pub source: DependencySource,
    pub source_span: Span,
    pub is_dev: bool,
    /// Capabilities granted to this direct dependency in this manifest.
    /// NOTE: Only grants in the ROOT manifest are honored; grants inside non-root manifests
    /// are ignored so transitive dependencies NEVER inherit capabilities.
    pub grants: CapabilitySet,
}

/// Parsed `ichor.toml` manifest supporting both single packages and multi-package workspaces.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub package: Option<PackageSection>,
    pub workspace: Option<WorkspaceSection>,
    pub toolchain: Option<ToolchainSection>,
    pub build: Option<BuildSection>,
    pub registries: BTreeMap<String, String>,
    pub dependencies: BTreeMap<String, DependencySpec>,
    pub dev_dependencies: BTreeMap<String, DependencySpec>,
    /// `[capabilities.<pkg>]` and `[grants]` / `[grants.<pkg>]` declared in this manifest.
    /// NOTE: Only grants in the ROOT manifest are honored.
    pub capability_grants: BTreeMap<String, CapabilitySet>,
}

pub(crate) fn manifest_err(file: &str, msg: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error("E0504", msg, span).with_file(file)
}

fn validate_allowed_keys(
    table: &BTreeMap<String, TomlValue>,
    table_name: &str,
    allowed: &[&str],
    key_spans: &BTreeMap<(String, String), Span>,
    file: &str,
) -> Result<(), Diagnostic> {
    for (k, v) in table {
        if !allowed.contains(&k.as_str()) {
            let sp = key_spans
                .get(&(table_name.to_string(), k.clone()))
                .copied()
                .unwrap_or_else(|| v.span());
            return Err(manifest_err(
                file,
                format!("unknown field `{}` in `[{}]`", k, table_name),
                sp,
            )
            .with_note(
                format!(
                    "valid fields in `[{}]` are: {}; remove or rename `{}` in `ichor.toml`",
                    table_name,
                    allowed.join(", "),
                    k
                ),
                None,
            ));
        }
    }
    Ok(())
}

fn validate_inline_keys(
    table: &BTreeMap<String, TomlValue>,
    context: &str,
    allowed: &[&str],
    file: &str,
) -> Result<(), Diagnostic> {
    for (k, v) in table {
        if !allowed.contains(&k.as_str()) {
            return Err(manifest_err(
                file,
                format!("unknown field `{}` in {}", k, context),
                v.span(),
            )
            .with_note(
                format!(
                    "valid fields in {} are: {}; remove or rename `{}` in `ichor.toml`",
                    context,
                    allowed.join(", "),
                    k
                ),
                None,
            ));
        }
    }
    Ok(())
}

fn parse_cap_array(
    val: &TomlValue,
    file: &str,
) -> Result<(BTreeSet<HostCapability>, BTreeMap<HostCapability, Span>), Diagnostic> {
    let Some(items) = val.as_str_array() else {
        return Err(manifest_err(
            file,
            "capability list must be an array of strings (e.g. `[\".Net\", \".Clock\"]`)",
            val.span(),
        ));
    };
    let mut set = BTreeSet::new();
    let mut spans = BTreeMap::new();
    for (s, sp) in items {
        let Some(cap) = HostCapability::parse(&s) else {
            return Err(manifest_err(
                file,
                format!(
                    "unknown host capability `{}` (valid capabilities: .Fs, .Net, .Process, .Env, .Stdio, .Tty, .Clock, .Random, .Db, .Scheduler, io, sys)",
                    s
                ),
                sp,
            )
            .with_note(
                "replace with one of the supported capability names in `ichor.toml`",
                None,
            ));
        };
        set.insert(cap);
        spans.insert(cap, sp);
    }
    Ok((set, spans))
}

fn parse_capability_fields(
    table: &BTreeMap<String, TomlValue>,
    file: &str,
) -> Result<CapabilitySet, Diagnostic> {
    let mut grants = CapabilitySet::deny_all();
    for key in ["unsafe", "allow_unsafe"] {
        if let Some(val) = table.get(key) {
            let Some(b) = val.as_bool() else {
                return Err(manifest_err(
                    file,
                    format!("`{}` must be a boolean (`true` or `false`)", key),
                    val.span(),
                ));
            };
            if b {
                grants.allow_unsafe = true;
                grants.unsafe_span = Some(val.span());
            }
        }
    }
    if let Some(val) = table.get("allow_ffi") {
        let Some(b) = val.as_bool() else {
            return Err(manifest_err(
                file,
                "`allow_ffi` must be a boolean (`true` or `false`)",
                val.span(),
            ));
        };
        if b {
            grants.allow_ffi = true;
            grants.ffi_span = Some(val.span());
        }
    }
    for key in ["caps", "runtime"] {
        if let Some(val) = table.get(key) {
            let (set, spans) = parse_cap_array(val, file)?;
            for c in set {
                grants.caps.insert(c);
            }
            for (c, sp) in spans {
                grants.cap_spans.entry(c).or_insert(sp);
            }
        }
    }
    for key in ["test_caps", "test"] {
        if let Some(val) = table.get(key) {
            let (set, spans) = parse_cap_array(val, file)?;
            for c in set {
                grants.test_caps.insert(c);
            }
            for (c, sp) in spans {
                grants.test_cap_spans.entry(c).or_insert(sp);
            }
        }
    }
    Ok(grants)
}

fn parse_dep_source_from_table(
    dep_name: &str,
    tbl: &BTreeMap<String, TomlValue>,
    table_span: Span,
    context: &str,
    file: &str,
) -> Result<(DependencySource, Span), Diagnostic> {
    validate_inline_keys(
        tbl,
        context,
        &[
            "path",
            "git",
            "rev",
            "tag",
            "branch",
            "version",
            "registry",
            "unsafe",
            "allow_unsafe",
            "allow_ffi",
            "caps",
            "runtime",
            "test_caps",
            "test",
        ],
        file,
    )?;

    let has_path = tbl.contains_key("path");
    let has_git = tbl.contains_key("git");
    let has_version = tbl.contains_key("version");

    if (has_path as u8 + has_git as u8 + has_version as u8) > 1 && has_path {
        return Err(manifest_err(
            file,
            format!(
                "dependency `{}` cannot combine `path` with `git` or `version`",
                dep_name
            ),
            table_span,
        )
        .with_note("choose one source type (`path`, `git`, or `version`)", None));
    }

    if let Some(path_val) = tbl.get("path") {
        let Some(path_str) = path_val.as_str() else {
            return Err(manifest_err(
                file,
                format!("`path` for dependency `{}` must be a string", dep_name),
                path_val.span(),
            ));
        };
        return Ok((DependencySource::Path(PathBuf::from(path_str)), path_val.span()));
    }

    if let Some(git_val) = tbl.get("git") {
        let Some(git_url) = git_val.as_str() else {
            return Err(manifest_err(
                file,
                format!("`git` URL for dependency `{}` must be a string", dep_name),
                git_val.span(),
            ));
        };
        let rev = match tbl.get("rev") {
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| {
                        manifest_err(file, format!("`rev` for `{}` must be a string", dep_name), v.span())
                    })?
                    .to_string(),
            ),
            None => None,
        };
        let tag = match tbl.get("tag") {
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| {
                        manifest_err(file, format!("`tag` for `{}` must be a string", dep_name), v.span())
                    })?
                    .to_string(),
            ),
            None => None,
        };
        let branch = match tbl.get("branch") {
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| {
                        manifest_err(
                            file,
                            format!("`branch` for `{}` must be a string", dep_name),
                            v.span(),
                        )
                    })?
                    .to_string(),
            ),
            None => None,
        };
        return Ok((
            DependencySource::Git {
                url: git_url.to_string(),
                rev,
                tag,
                branch,
            },
            git_val.span(),
        ));
    }

    if let Some(ver_val) = tbl.get("version") {
        let Some(ver_str) = ver_val.as_str() else {
            return Err(manifest_err(
                file,
                format!("`version` for dependency `{}` must be a string", dep_name),
                ver_val.span(),
            ));
        };
        let registry = match tbl.get("registry") {
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| {
                        manifest_err(
                            file,
                            format!("`registry` for `{}` must be a string", dep_name),
                            v.span(),
                        )
                    })?
                    .to_string(),
            ),
            None => None,
        };
        return Ok((
            DependencySource::Registry {
                version_req: ver_str.to_string(),
                registry,
            },
            ver_val.span(),
        ));
    }

    Err(manifest_err(
        file,
        format!(
            "dependency `{}` must specify a source (`path`, `git`, or `version`)",
            dep_name
        ),
        table_span,
    )
    .with_note(
        format!(
            "example: `{} = {{ path = \"deps/{}\" }}` or `{} = \"^1.0\"`",
            dep_name, dep_name, dep_name
        ),
        None,
    ))
}

fn parse_dep_entry(
    dep_name: &str,
    dep_val: &TomlValue,
    is_dev: bool,
    file: &str,
) -> Result<DependencySpec, Diagnostic> {
    match dep_val {
        TomlValue::Str(s, sp) => {
            let source = if looks_like_version_req(s) {
                DependencySource::Registry {
                    version_req: s.clone(),
                    registry: None,
                }
            } else {
                DependencySource::Path(PathBuf::from(s))
            };
            Ok(DependencySpec {
                name: dep_name.to_string(),
                source,
                source_span: *sp,
                is_dev,
                grants: CapabilitySet::deny_all(),
            })
        }
        TomlValue::InlineTable(tbl, sp) => {
            let ctx = format!("dependency `{}`", dep_name);
            let (source, source_span) =
                parse_dep_source_from_table(dep_name, tbl, *sp, &ctx, file)?;
            let grants = parse_capability_fields(tbl, file)?;
            Ok(DependencySpec {
                name: dep_name.to_string(),
                source,
                source_span,
                is_dev,
                grants,
            })
        }
        _ => Err(manifest_err(
            file,
            format!(
                "invalid dependency entry for `{}`; expected version string or inline table `{{ path/git/version = \"...\" }}`",
                dep_name
            ),
            dep_val.span(),
        )),
    }
}

impl Manifest {
    /// Reads and parses an `ichor.toml` manifest from disk.
    pub fn from_path(path: &Path) -> Result<Self, Diagnostic> {
        let file_str = path.display().to_string();
        let source = std::fs::read_to_string(path).map_err(|e| {
            manifest_err(
                &file_str,
                format!("failed to read manifest `{}`: {}", path.display(), e),
                Span::dummy(),
            )
            .with_note(
                "run `ichor pkg init` to create a new `ichor.toml` or pass `--manifest-path`",
                None,
            )
        })?;
        Self::parse(&source, path)
    }

    /// Parses an `ichor.toml` manifest from source text with strict schema validation.
    pub fn parse(source: &str, manifest_path: &Path) -> Result<Self, Diagnostic> {
        let file_str = manifest_path.display().to_string();
        let doc = parse_toml(source, &file_str)?;

        // Reject unknown top-level tables with exact file/line/column spans.
        for (table_name, tbl) in &doc.tables {
            if table_name.is_empty() {
                if let Some((k, v)) = tbl.iter().next() {
                    let sp = doc
                        .key_spans
                        .get(&(String::new(), k.clone()))
                        .copied()
                        .unwrap_or_else(|| v.span());
                    return Err(manifest_err(
                        &file_str,
                        format!("unexpected top-level key `{}` outside any table section", k),
                        sp,
                    )
                    .with_note(
                        "place keys under a valid section such as `[package]`, `[workspace]`, `[dependencies]`, `[capabilities]`, `[grants]`, or `[toolchain]`",
                        None,
                    ));
                }
                continue;
            }
            let valid = matches!(
                table_name.as_str(),
                "package"
                    | "workspace"
                    | "dependencies"
                    | "dev-dependencies"
                    | "capabilities"
                    | "grants"
                    | "toolchain"
                    | "build"
                    | "registries"
                    | "registry"
            ) || table_name.starts_with("dependencies.")
                || table_name.starts_with("dev-dependencies.")
                || table_name.starts_with("capabilities.")
                || table_name.starts_with("grants.")
                || table_name.starts_with("registries.");

            if !valid {
                let sp = doc
                    .table_spans
                    .get(table_name)
                    .copied()
                    .unwrap_or(Span::dummy());
                return Err(manifest_err(
                    &file_str,
                    format!("unknown manifest section `[{}]` in `ichor.toml`", table_name),
                    sp,
                )
                .with_note(
                    "valid sections are: `[package]`, `[workspace]`, `[dependencies]`, `[dev-dependencies]`, `[capabilities]`, `[grants]`, `[toolchain]`, `[registries]`",
                    None,
                ));
            }
        }

        let has_package = doc.tables.contains_key("package");
        let has_workspace = doc.tables.contains_key("workspace");
        if !has_package && !has_workspace {
            return Err(manifest_err(
                &file_str,
                "missing required `[package]` or `[workspace]` table in `ichor.toml`",
                Span::dummy(),
            )
            .with_note(
                "add a `[package]` section with `name = \"...\"` or a `[workspace]` section with `members = [...]`",
                None,
            ));
        }

        // Parse `[package]` if present
        let mut package = if let Some(pkg_tbl) = doc.tables.get("package") {
            validate_allowed_keys(
                pkg_tbl,
                "package",
                &[
                    "name",
                    "version",
                    "edition",
                    "entry",
                    "description",
                    "license",
                    "authors",
                    "unsafe",
                    "allow_unsafe",
                    "allow_ffi",
                    "caps",
                    "test_caps",
                ],
                &doc.key_spans,
                &file_str,
            )?;

            let name = pkg_tbl
                .get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    let sp = doc
                        .table_spans
                        .get("package")
                        .copied()
                        .unwrap_or(Span::dummy());
                    manifest_err(
                        &file_str,
                        "missing required string field `name` in `[package]`",
                        sp,
                    )
                    .with_note("add `name = \"my_pkg\"` under `[package]` in `ichor.toml`", None)
                })?
                .to_string();

            let version = pkg_tbl
                .get("version")
                .and_then(|v| v.as_str())
                .unwrap_or("0.1.0")
                .to_string();

            let edition = pkg_tbl
                .get("edition")
                .and_then(|v| v.as_str())
                .map(str::to_string);

            let entry = pkg_tbl
                .get("entry")
                .and_then(|v| v.as_str())
                .map(PathBuf::from);

            let description = pkg_tbl
                .get("description")
                .and_then(|v| v.as_str())
                .map(str::to_string);

            let license = pkg_tbl
                .get("license")
                .and_then(|v| v.as_str())
                .map(str::to_string);

            let authors = pkg_tbl
                .get("authors")
                .and_then(|v| v.as_str_array())
                .map(|arr| arr.into_iter().map(|(s, _)| s).collect())
                .unwrap_or_default();

            let mut explicit_unsafe = None;
            for key in ["unsafe", "allow_unsafe"] {
                if let Some(v) = pkg_tbl.get(key) {
                    let Some(b) = v.as_bool() else {
                        return Err(manifest_err(
                            &file_str,
                            format!("`{}` in `[package]` must be a boolean", key),
                            v.span(),
                        ));
                    };
                    explicit_unsafe = Some((b, v.span()));
                }
            }

            let explicit_ffi = if let Some(v) = pkg_tbl.get("allow_ffi") {
                let Some(b) = v.as_bool() else {
                    return Err(manifest_err(
                        &file_str,
                        "`allow_ffi` in `[package]` must be a boolean",
                        v.span(),
                    ));
                };
                Some((b, v.span()))
            } else {
                None
            };

            let explicit_caps = if let Some(v) = pkg_tbl.get("caps") {
                Some(parse_cap_array(v, &file_str)?)
            } else {
                None
            };

            let explicit_test_caps = if let Some(v) = pkg_tbl.get("test_caps") {
                Some(parse_cap_array(v, &file_str)?)
            } else {
                None
            };

            Some(PackageSection {
                name,
                version,
                edition,
                entry,
                description,
                license,
                authors,
                bins: Vec::new(),
                examples: Vec::new(),
                explicit_unsafe,
                explicit_ffi,
                explicit_caps,
                explicit_test_caps,
            })
        } else {
            None
        };

        // Validate and parse `[[bin]]` and `[[example]]` array tables
        for arr_name in doc.array_tables.keys() {
            if !matches!(arr_name.as_str(), "bin" | "example") {
                return Err(manifest_err(
                    &file_str,
                    format!(
                        "unknown manifest array-of-tables `[[{}]]` in `ichor.toml`",
                        arr_name
                    ),
                    Span::dummy(),
                )
                .with_note("valid array-of-tables sections are `[[bin]]` and `[[example]]`", None));
            }
        }
        if let Some(bin_entries) = doc.array_tables.get("bin") {
            let Some(pkg) = package.as_mut() else {
                return Err(manifest_err(
                    &file_str,
                    "`[[bin]]` requires a `[package]` section in `ichor.toml`",
                    Span::dummy(),
                ));
            };
            for tbl in bin_entries {
                for (k, v) in tbl {
                    if !matches!(k.as_str(), "name" | "path") {
                        return Err(manifest_err(
                            &file_str,
                            format!("unknown field `{}` in `[[bin]]`", k),
                            v.span(),
                        )
                        .with_note("valid fields for `[[bin]]` are `name` and `path`", None));
                    }
                }
                let bin_name = tbl
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        manifest_err(
                            &file_str,
                            "missing required string field `name` in `[[bin]]`",
                            Span::dummy(),
                        )
                    })?
                    .to_string();
                let bin_path = tbl
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(format!("src/bin/{}.ichor", bin_name)));
                pkg.bins.push(TargetSpec {
                    name: bin_name,
                    path: bin_path,
                });
            }
        }
        if let Some(ex_entries) = doc.array_tables.get("example") {
            let Some(pkg) = package.as_mut() else {
                return Err(manifest_err(
                    &file_str,
                    "`[[example]]` requires a `[package]` section in `ichor.toml`",
                    Span::dummy(),
                ));
            };
            for tbl in ex_entries {
                for (k, v) in tbl {
                    if !matches!(k.as_str(), "name" | "path") {
                        return Err(manifest_err(
                            &file_str,
                            format!("unknown field `{}` in `[[example]]`", k),
                            v.span(),
                        )
                        .with_note("valid fields for `[[example]]` are `name` and `path`", None));
                    }
                }
                let ex_name = tbl
                    .get("name")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        manifest_err(
                            &file_str,
                            "missing required string field `name` in `[[example]]`",
                            Span::dummy(),
                        )
                    })?
                    .to_string();
                let ex_path = tbl
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from(format!("examples/{}.ichor", ex_name)));
                pkg.examples.push(TargetSpec {
                    name: ex_name,
                    path: ex_path,
                });
            }
        }

        // Parse `[capabilities]` section (package's own runtime/test capability declarations)
        if let Some(caps_tbl) = doc.tables.get("capabilities") {
            validate_allowed_keys(
                caps_tbl,
                "capabilities",
                &[
                    "caps",
                    "runtime",
                    "test_caps",
                    "test",
                    "unsafe",
                    "allow_unsafe",
                    "allow_ffi",
                ],
                &doc.key_spans,
                &file_str,
            )?;
            if let Some(pkg) = package.as_mut() {
                for key in ["unsafe", "allow_unsafe"] {
                    if let Some(v) = caps_tbl.get(key) {
                        let Some(b) = v.as_bool() else {
                            return Err(manifest_err(
                                &file_str,
                                format!("`{}` in `[capabilities]` must be a boolean", key),
                                v.span(),
                            ));
                        };
                        pkg.explicit_unsafe = Some((b, v.span()));
                    }
                }
                if let Some(v) = caps_tbl.get("allow_ffi") {
                    let Some(b) = v.as_bool() else {
                        return Err(manifest_err(
                            &file_str,
                            "`allow_ffi` in `[capabilities]` must be a boolean",
                            v.span(),
                        ));
                    };
                    pkg.explicit_ffi = Some((b, v.span()));
                }
                for key in ["caps", "runtime"] {
                    if let Some(v) = caps_tbl.get(key) {
                        let (set, spans) = parse_cap_array(v, &file_str)?;
                        let entry = pkg
                            .explicit_caps
                            .get_or_insert_with(|| (BTreeSet::new(), BTreeMap::new()));
                        for c in set {
                            entry.0.insert(c);
                        }
                        for (c, sp) in spans {
                            entry.1.entry(c).or_insert(sp);
                        }
                    }
                }
                for key in ["test_caps", "test"] {
                    if let Some(v) = caps_tbl.get(key) {
                        let (set, spans) = parse_cap_array(v, &file_str)?;
                        let entry = pkg
                            .explicit_test_caps
                            .get_or_insert_with(|| (BTreeSet::new(), BTreeMap::new()));
                        for c in set {
                            entry.0.insert(c);
                        }
                        for (c, sp) in spans {
                            entry.1.entry(c).or_insert(sp);
                        }
                    }
                }
            }
        }

        // Parse `[workspace]`
        let workspace = if let Some(ws_tbl) = doc.tables.get("workspace") {
            validate_allowed_keys(
                ws_tbl,
                "workspace",
                &["members", "exclude", "resolver"],
                &doc.key_spans,
                &file_str,
            )?;
            let members = match ws_tbl.get("members") {
                Some(v) => v
                    .as_str_array()
                    .ok_or_else(|| {
                        manifest_err(
                            &file_str,
                            "`members` in `[workspace]` must be an array of glob strings",
                            v.span(),
                        )
                    })?
                    .into_iter()
                    .map(|(s, _)| s)
                    .collect(),
                None => Vec::new(),
            };
            let exclude = match ws_tbl.get("exclude") {
                Some(v) => v
                    .as_str_array()
                    .ok_or_else(|| {
                        manifest_err(
                            &file_str,
                            "`exclude` in `[workspace]` must be an array of glob strings",
                            v.span(),
                        )
                    })?
                    .into_iter()
                    .map(|(s, _)| s)
                    .collect(),
                None => Vec::new(),
            };
            let resolver = ws_tbl
                .get("resolver")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            Some(WorkspaceSection {
                members,
                exclude,
                resolver,
            })
        } else {
            None
        };

        // Parse `[toolchain]`
        let toolchain = if let Some(tc_tbl) = doc.tables.get("toolchain") {
            validate_allowed_keys(
                tc_tbl,
                "toolchain",
                &["version", "channel", "components"],
                &doc.key_spans,
                &file_str,
            )?;
            let ver_val = tc_tbl.get("version").ok_or_else(|| {
                let sp = doc
                    .table_spans
                    .get("toolchain")
                    .copied()
                    .unwrap_or(Span::dummy());
                manifest_err(
                    &file_str,
                    "missing required string field `version` in `[toolchain]`",
                    sp,
                )
                .with_note("run `ichor toolchain pin 0.1.0` or add `version = \"0.1.0\"` under `[toolchain]`", None)
            })?;
            let Some(ver_str) = ver_val.as_str() else {
                return Err(manifest_err(
                    &file_str,
                    "`version` in `[toolchain]` must be a string",
                    ver_val.span(),
                ));
            };
            let channel = tc_tbl
                .get("channel")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let components = tc_tbl
                .get("components")
                .and_then(|v| v.as_str_array())
                .map(|arr| arr.into_iter().map(|(s, _)| s).collect())
                .unwrap_or_default();
            Some(ToolchainSection {
                version: ver_str.to_string(),
                version_span: ver_val.span(),
                channel,
                components,
            })
        } else {
            None
        };

        // Parse `[build]`
        let build = if let Some(build_tbl) = doc.tables.get("build") {
            validate_allowed_keys(
                build_tbl,
                "build",
                &["linker"],
                &doc.key_spans,
                &file_str,
            )?;
            let linker = if let Some(val) = build_tbl.get("linker") {
                let Some(s) = val.as_str() else {
                    return Err(manifest_err(
                        &file_str,
                        "`linker` in `[build]` must be a string (e.g. `linker = \"mold\"` or `linker = \"/usr/bin/ld.lld\"`)",
                        val.span(),
                    ));
                };
                Some(s.to_string())
            } else {
                None
            };
            Some(BuildSection { linker })
        } else {
            None
        };

        // Parse `[registries]` and `[registry]`
        let mut registries: BTreeMap<String, String> = BTreeMap::new();
        if let Some(reg_tbl) = doc.tables.get("registries") {
            for (k, v) in reg_tbl {
                match v {
                    TomlValue::Str(url, _) => {
                        registries.insert(k.clone(), url.clone());
                    }
                    TomlValue::InlineTable(sub, sp) => {
                        let url = sub
                            .get("index")
                            .or_else(|| sub.get("url"))
                            .and_then(|u| u.as_str())
                            .ok_or_else(|| {
                                manifest_err(
                                    &file_str,
                                    format!("registry `{}` must specify `index` or `url`", k),
                                    *sp,
                                )
                            })?;
                        registries.insert(k.clone(), url.to_string());
                    }
                    _ => {
                        return Err(manifest_err(
                            &file_str,
                            format!("invalid registry entry for `{}` in `[registries]`", k),
                            v.span(),
                        ));
                    }
                }
            }
        }
        if let Some(reg_tbl) = doc.tables.get("registry") {
            validate_allowed_keys(
                reg_tbl,
                "registry",
                &["default", "index", "url"],
                &doc.key_spans,
                &file_str,
            )?;
            if let Some(url) = reg_tbl
                .get("index")
                .or_else(|| reg_tbl.get("url"))
                .or_else(|| reg_tbl.get("default"))
                .and_then(|v| v.as_str())
            {
                registries
                    .entry("default".to_string())
                    .or_insert_with(|| url.to_string());
            }
        }
        for (table_name, tbl) in &doc.tables {
            if let Some(reg_name) = table_name.strip_prefix("registries.") {
                validate_allowed_keys(
                    tbl,
                    table_name,
                    &["index", "url"],
                    &doc.key_spans,
                    &file_str,
                )?;
                let url = tbl
                    .get("index")
                    .or_else(|| tbl.get("url"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        let sp = doc
                            .table_spans
                            .get(table_name)
                            .copied()
                            .unwrap_or(Span::dummy());
                        manifest_err(
                            &file_str,
                            format!("`[{}]` must specify `index` or `url`", table_name),
                            sp,
                        )
                    })?;
                registries.insert(reg_name.to_string(), url.to_string());
            }
        }

        // Parse `[dependencies]` and `[dev-dependencies]`
        let mut dependencies: BTreeMap<String, DependencySpec> = BTreeMap::new();
        let mut dev_dependencies: BTreeMap<String, DependencySpec> = BTreeMap::new();

        if let Some(dep_tbl) = doc.tables.get("dependencies") {
            for (dep_name, dep_val) in dep_tbl {
                let spec = parse_dep_entry(dep_name, dep_val, false, &file_str)?;
                dependencies.insert(dep_name.clone(), spec);
            }
        }
        if let Some(dep_tbl) = doc.tables.get("dev-dependencies") {
            for (dep_name, dep_val) in dep_tbl {
                let spec = parse_dep_entry(dep_name, dep_val, true, &file_str)?;
                dev_dependencies.insert(dep_name.clone(), spec);
            }
        }

        // Parse `[grants]` shorthand table (`pkg = [".Net", ".Clock"]` or `pkg = { caps = [...] }`)
        let mut capability_grants: BTreeMap<String, CapabilitySet> = BTreeMap::new();
        if let Some(grants_tbl) = doc.tables.get("grants") {
            for (pkg_name, val) in grants_tbl {
                let grants = match val {
                    TomlValue::Array(_, _) => {
                        let (set, spans) = parse_cap_array(val, &file_str)?;
                        CapabilitySet {
                            caps: set,
                            cap_spans: spans,
                            ..Default::default()
                        }
                    }
                    TomlValue::InlineTable(tbl, _) => {
                        validate_inline_keys(
                            tbl,
                            &format!("`[grants]` entry `{}`", pkg_name),
                            &[
                                "caps",
                                "runtime",
                                "test_caps",
                                "test",
                                "unsafe",
                                "allow_unsafe",
                                "allow_ffi",
                            ],
                            &file_str,
                        )?;
                        parse_capability_fields(tbl, &file_str)?
                    }
                    _ => {
                        return Err(manifest_err(
                            &file_str,
                            format!(
                                "invalid grant for `{}` in `[grants]`; expected capability array `[\".Net\"]` or inline table",
                                pkg_name
                            ),
                            val.span(),
                        ));
                    }
                };
                capability_grants
                    .entry(pkg_name.clone())
                    .or_default()
                    .union_with(&grants);
            }
        }

        // Subtable forms: `[dependencies.<name>]`, `[dev-dependencies.<name>]`,
        // `[capabilities.<name>]`, `[grants.<name>]`
        for (table_name, tbl) in &doc.tables {
            let tbl_span = doc
                .table_spans
                .get(table_name)
                .copied()
                .unwrap_or(Span::dummy());
            if let Some(dep_name) = table_name.strip_prefix("dependencies.") {
                let (source, source_span) = parse_dep_source_from_table(
                    dep_name,
                    tbl,
                    tbl_span,
                    &format!("`[dependencies.{}]`", dep_name),
                    &file_str,
                )?;
                let grants = parse_capability_fields(tbl, &file_str)?;
                dependencies.insert(
                    dep_name.to_string(),
                    DependencySpec {
                        name: dep_name.to_string(),
                        source,
                        source_span,
                        is_dev: false,
                        grants,
                    },
                );
            } else if let Some(dep_name) = table_name.strip_prefix("dev-dependencies.") {
                let (source, source_span) = parse_dep_source_from_table(
                    dep_name,
                    tbl,
                    tbl_span,
                    &format!("`[dev-dependencies.{}]`", dep_name),
                    &file_str,
                )?;
                let grants = parse_capability_fields(tbl, &file_str)?;
                dev_dependencies.insert(
                    dep_name.to_string(),
                    DependencySpec {
                        name: dep_name.to_string(),
                        source,
                        source_span,
                        is_dev: true,
                        grants,
                    },
                );
            } else if let Some(cap_pkg) = table_name.strip_prefix("capabilities.") {
                validate_allowed_keys(
                    tbl,
                    table_name,
                    &[
                        "unsafe",
                        "allow_unsafe",
                        "allow_ffi",
                        "caps",
                        "runtime",
                        "test_caps",
                        "test",
                    ],
                    &doc.key_spans,
                    &file_str,
                )?;
                let grants = parse_capability_fields(tbl, &file_str)?;
                capability_grants
                    .entry(cap_pkg.to_string())
                    .or_default()
                    .union_with(&grants);
            } else if let Some(grant_pkg) = table_name.strip_prefix("grants.") {
                validate_allowed_keys(
                    tbl,
                    table_name,
                    &[
                        "unsafe",
                        "allow_unsafe",
                        "allow_ffi",
                        "caps",
                        "runtime",
                        "test_caps",
                        "test",
                    ],
                    &doc.key_spans,
                    &file_str,
                )?;
                let grants = parse_capability_fields(tbl, &file_str)?;
                capability_grants
                    .entry(grant_pkg.to_string())
                    .or_default()
                    .union_with(&grants);
            }
        }

        let root_dir = manifest_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        Ok(Manifest {
            manifest_path: manifest_path.to_path_buf(),
            root_dir,
            package,
            workspace,
            toolchain,
            build,
            registries,
            dependencies,
            dev_dependencies,
            capability_grants,
        })
    }

    pub fn is_workspace(&self) -> bool {
        self.workspace.is_some()
    }

    pub fn package_name(&self) -> String {
        self.package
            .as_ref()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| {
                self.root_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("workspace")
                    .to_string()
            })
    }

    /// Resolves the registry URL for a named or default registry (checking `[registries]` and `ICHOR_REGISTRY`).
    pub fn resolve_registry_url(&self, registry_name: Option<&str>) -> Option<String> {
        if let Some(name) = registry_name {
            if name.starts_with("http://")
                || name.starts_with("https://")
                || name.starts_with("file://")
            {
                return Some(name.to_string());
            }
            if let Some(url) = self.registries.get(name) {
                return Some(url.clone());
            }
        }
        if let Some(url) = self.registries.get("default") {
            return Some(url.clone());
        }
        if let Ok(env_url) = std::env::var("ICHOR_REGISTRY") {
            if !env_url.trim().is_empty() {
                return Some(env_url);
            }
        }
        self.registries.values().next().cloned()
    }

    /// Returns the capability set explicitly requested in `[package]` / `[capabilities]` of this manifest.
    pub fn requested_capabilities(&self) -> CapabilitySet {
        let mut req = CapabilitySet::deny_all();
        let Some(pkg) = &self.package else {
            return req;
        };
        if let Some((true, sp)) = pkg.explicit_unsafe {
            req.allow_unsafe = true;
            req.unsafe_span = Some(sp);
        }
        if let Some((true, sp)) = pkg.explicit_ffi {
            req.allow_ffi = true;
            req.ffi_span = Some(sp);
        }
        if let Some((caps, spans)) = &pkg.explicit_caps {
            req.caps = caps.clone();
            req.cap_spans = spans.clone();
        }
        if let Some((tcaps, tspans)) = &pkg.explicit_test_caps {
            req.test_caps = tcaps.clone();
            req.test_cap_spans = tspans.clone();
        }
        req
    }

    /// Expands `[workspace]` member globs minus `exclude` globs into sorted manifest paths.
    pub fn expand_workspace_members(&self) -> Result<Vec<PathBuf>, Diagnostic> {
        let Some(ws) = &self.workspace else {
            return Ok(Vec::new());
        };
        let file_str = self.manifest_path.display().to_string();
        let mut candidates: BTreeSet<PathBuf> = BTreeSet::new();

        // Collect all subdirectories containing `ichor.toml` under `self.root_dir` (excluding root itself).
        let mut all_dirs: Vec<(String, PathBuf)> = Vec::new();
        collect_manifest_dirs(&self.root_dir, &self.root_dir, &mut all_dirs);

        for pattern in &ws.members {
            let norm_pat = pattern.trim().trim_end_matches('/').replace('\\', "/");
            if norm_pat.is_empty() || norm_pat == "." {
                continue;
            }
            let mut matched_any = false;
            for (rel_str, dir_path) in &all_dirs {
                if glob_match(&norm_pat, rel_str) {
                    matched_any = true;
                    candidates.insert(dir_path.join(MANIFEST_FILENAME));
                }
            }
            // If literal path (no wildcards) doesn't exist, return actionable diagnostic.
            if !matched_any
                && !norm_pat.contains('*')
                && !norm_pat.contains('?')
            {
                let expected = self.root_dir.join(&norm_pat).join(MANIFEST_FILENAME);
                if !expected.is_file() {
                    return Err(manifest_err(
                        &file_str,
                        format!(
                            "workspace member `{}` has no `{}` at `{}`",
                            norm_pat,
                            MANIFEST_FILENAME,
                            expected.display()
                        ),
                        Span::dummy(),
                    )
                    .with_note(
                        format!(
                            "create `{}` with `ichor pkg init {}` or remove `{}` from `[workspace].members`",
                            expected.display(),
                            norm_pat,
                            norm_pat
                        ),
                        None,
                    ));
                }
                candidates.insert(expected);
            }
        }

        // Apply exclude globs
        let mut result = Vec::new();
        for mp in candidates {
            let rel_dir = mp
                .parent()
                .and_then(|p| p.strip_prefix(&self.root_dir).ok())
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let excluded = ws.exclude.iter().any(|ex| {
                let norm_ex = ex.trim().trim_end_matches('/').replace('\\', "/");
                glob_match(&norm_ex, &rel_dir)
            });
            if !excluded {
                result.push(mp);
            }
        }
        result.sort();
        Ok(result)
    }
}

fn collect_manifest_dirs(root: &Path, current: &Path, out: &mut Vec<(String, PathBuf)>) {
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | "target" | ".ichor-cache" | ".ichor" | "node_modules"
        ) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            if path.join(MANIFEST_FILENAME).is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push((rel.to_string_lossy().replace('\\', "/"), path.clone()));
                }
            }
            collect_manifest_dirs(root, &path, out);
        }
    }
}

/// Pure-Rust path glob matcher supporting `*` (single segment), `**` (zero or more segments), and `?`.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let path_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    glob_match_segs(&pat_segs, &path_segs)
}

fn glob_match_segs(pat: &[&str], path: &[&str]) -> bool {
    if pat.is_empty() {
        return path.is_empty();
    }
    if pat[0] == "**" {
        // `**` matches 0 or more path segments.
        if glob_match_segs(&pat[1..], path) {
            return true;
        }
        if !path.is_empty() {
            return glob_match_segs(pat, &path[1..]);
        }
        return false;
    }
    if path.is_empty() {
        return false;
    }
    if segment_match(pat[0], path[0]) {
        glob_match_segs(&pat[1..], &path[1..])
    } else {
        false
    }
}

fn segment_match(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Resolution options controlling offline, locked, and dev-dependency behavior.
#[derive(Debug, Clone, Default)]
pub struct ResolveOptions {
    pub offline: bool,
    pub locked: bool,
    pub include_dev: bool,
    /// Package names whose existing lockfile pins should be ignored during resolution (e.g. `ichor pkg update <pkg>`).
    pub unlocked_packages: BTreeSet<String>,
}

/// Returns `true` when `source` refers to a local root, workspace, or path package
/// whose working-tree source files are not content-hashed in `ichor.lock`.
pub fn is_local_package_source(source: &str) -> bool {
    source == "." || source.starts_with("path+")
}

/// A resolved package node in the workspace/dependency graph.
#[derive(Debug, Clone)]
pub struct ResolvedPackage {
    /// Canonical package identity key in `PackageGraph.packages` (`<name>@<canonical_root_dir>`).
    pub id: String,
    pub name: String,
    pub version: String,
    pub root_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub entry_file: PathBuf,
    /// Library entry point (`src/lib.ichor` or `lib.ichor`), if present.
    pub lib_target: Option<PathBuf>,
    /// Binary targets (`[[bin]]`, `src/bin/*.ichor`, and default `src/main.ichor` / legacy `entry`).
    pub bin_targets: Vec<TargetSpec>,
    /// Example targets (`[[example]]` and `examples/*.ichor`).
    pub example_targets: Vec<TargetSpec>,
    pub is_root: bool,
    pub is_workspace_member: bool,
    /// Canonical source string (`path+...`, `git+<url>#<rev>`, `registry+<index_url>`).
    pub source_id: String,
    /// Resolved SHA-256 content hash (`sha256:<64 hex>`) for registry/Git packages; empty for local packages.
    pub checksum: String,
    /// `None` for root or direct dependencies; chain of parent package names for transitive deps.
    pub parent_chain: Vec<String>,
    /// Direct dependencies of this package (`alias -> canonical_package_id`).
    pub direct_deps: BTreeMap<String, String>,
    /// Capabilities requested in this package's own `[package]` / `[capabilities]` section.
    pub requested: CapabilitySet,
    /// Effective capabilities granted to this package (default-deny for non-root; granted ONLY by root `ichor.toml`).
    pub granted: CapabilitySet,
}

impl ResolvedPackage {
    /// Constructs a synthetic default-deny package descriptor for unowned non-`std` source files
    /// so capability enforcement fails closed when `owner_of_file` returns `None`.
    pub fn unowned_default_deny(file_path: &Path) -> Self {
        let root_dir = file_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        ResolvedPackage {
            id: format!("<unowned>@{}", file_path.display()),
            name: "<unowned>".to_string(),
            version: "0.0.0".to_string(),
            root_dir,
            manifest_path: PathBuf::new(),
            entry_file: file_path.to_path_buf(),
            lib_target: None,
            bin_targets: Vec::new(),
            example_targets: Vec::new(),
            is_root: false,
            is_workspace_member: false,
            source_id: "<unowned>".to_string(),
            checksum: String::new(),
            parent_chain: Vec::new(),
            direct_deps: BTreeMap::new(),
            requested: CapabilitySet::deny_all(),
            granted: CapabilitySet::deny_all(),
        }
    }

    pub fn find_bin(&self, name: &str) -> Option<&TargetSpec> {
        self.bin_targets.iter().find(|t| t.name == name)
    }

    pub fn find_example(&self, name: &str) -> Option<&TargetSpec> {
        self.example_targets.iter().find(|t| t.name == name)
    }

    pub fn has_bins(&self) -> bool {
        !self.bin_targets.is_empty()
    }

    pub fn has_lib(&self) -> bool {
        self.lib_target.is_some()
    }

    pub fn is_transitive(&self) -> bool {
        self.parent_chain.len() > 1
    }

    pub fn dependency_description(&self) -> String {
        if self.is_root {
            format!("root package `{}`", self.name)
        } else if self.is_workspace_member {
            format!("workspace member `{}`", self.name)
        } else if self.parent_chain.len() > 1 {
            format!(
                "transitive dependency `{}` (via `{}`)",
                self.name,
                self.parent_chain[1..].join(" -> ")
            )
        } else {
            format!("dependency `{}`", self.name)
        }
    }
}

/// Complete resolved package graph rooted at an application or workspace `ichor.toml`.
#[derive(Debug, Clone)]
pub struct PackageGraph {
    pub root_name: String,
    pub root_dir: PathBuf,
    pub root_manifest_path: PathBuf,
    pub is_workspace: bool,
    pub workspace_members: Vec<String>,
    pub toolchain_version: Option<String>,
    pub build_linker: Option<String>,
    pub include_dev: bool,
    pub dev_dependency_names: BTreeSet<String>,
    pub packages: BTreeMap<String, ResolvedPackage>,
}

impl PackageGraph {
    /// Resolves the root `ichor.toml` (single package or workspace) and all direct and transitive dependencies.
    pub fn resolve(root_manifest_path: &Path) -> Result<Self, Diagnostic> {
        Self::resolve_with_options(root_manifest_path, &ResolveOptions::default())
    }

    /// Resolves the root `ichor.toml` with explicit `ResolveOptions` (`--offline`, `--locked`, etc.).
    pub fn resolve_with_options(
        root_manifest_path: &Path,
        options: &ResolveOptions,
    ) -> Result<Self, Diagnostic> {
        let canonical_root_manifest = std::fs::canonicalize(root_manifest_path)
            .unwrap_or_else(|_| root_manifest_path.to_path_buf());
        let root_manifest = Manifest::from_path(&canonical_root_manifest)?;
        let root_name = root_manifest.package_name();
        let root_dir = root_manifest.root_dir.clone();
        let is_workspace = root_manifest.is_workspace();
        let toolchain_version = root_manifest.toolchain.as_ref().map(|t| t.version.clone());
        let build_linker = root_manifest
            .build
            .as_ref()
            .and_then(|b| b.linker.clone());

        // Load existing lockfile if present (for pinned versions/checksums when resolving registry deps)
        let lock_path = root_dir.join(LOCKFILE_FILENAME);
        let existing_lock = if lock_path.is_file() {
            std::fs::read_to_string(&lock_path)
                .ok()
                .and_then(|s| Lockfile::parse(&s, &lock_path).ok())
        } else {
            None
        };

        // Compute root package's own effective capabilities:
        let mut root_granted = CapabilitySet::allow_all();
        if let Some(pkg) = &root_manifest.package {
            if let Some((b, _)) = pkg.explicit_unsafe {
                root_granted.allow_unsafe = b;
            }
            if let Some((b, _)) = pkg.explicit_ffi {
                root_granted.allow_ffi = b;
            }
            if let Some((caps, _)) = &pkg.explicit_caps {
                root_granted.caps = caps.clone();
            }
            if let Some((tcaps, _)) = &pkg.explicit_test_caps {
                root_granted.test_caps = tcaps.clone();
            }
        }

        // Collect named grants declared by the ROOT manifest (`[capabilities.<pkg>]` and `[grants]` / `[grants.<pkg>]`).
        // Inline grants on `[dependencies]` / `[dev-dependencies]` are bound directly to each
        // resolved direct dependency's canonical package identity during traversal.
        let mut root_named_grants: BTreeMap<String, CapabilitySet> = BTreeMap::new();
        for (pkg_name, grants) in &root_manifest.capability_grants {
            root_named_grants
                .entry(pkg_name.clone())
                .or_default()
                .union_with(grants);
        }

        // Also check if an ancestor workspace `ichor.toml` provides root grants or registries
        if !is_workspace {
            if let Some(ws_manifest_path) = discover_enclosing_workspace(&root_dir) {
                if let Ok(ws_manifest) = Manifest::from_path(&ws_manifest_path) {
                    for (pkg_name, grants) in &ws_manifest.capability_grants {
                        root_named_grants
                            .entry(pkg_name.clone())
                            .or_default()
                            .union_with(grants);
                    }
                }
            }
        }

        let mut packages: BTreeMap<String, ResolvedPackage> = BTreeMap::new();
        let mut active: BTreeSet<PathBuf> = BTreeSet::new();
        let mut workspace_members: Vec<String> = Vec::new();
        let mut direct_root_dep_grants: BTreeMap<String, CapabilitySet> = BTreeMap::new();
        let mut direct_root_dep_aliases: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

        struct ResolveCtx<'a> {
            root_manifest: &'a Manifest,
            root_dir: &'a Path,
            root_granted: &'a CapabilitySet,
            existing_lock: Option<&'a Lockfile>,
            options: &'a ResolveOptions,
            solved_registry: BTreeMap<(String, String), IndexVersionRecord>,
        }

        // Pre-pass: collect dev-dependency names and registry constraints across root, workspace members,
        // and local path dependencies so the backtracking SemVer solver can unify overlapping versions.
        let mut dev_dependency_names: BTreeSet<String> = BTreeSet::new();
        let mut root_reg_constraints: Vec<RegistryConstraint> = Vec::new();
        let mut prepass_visited: BTreeSet<PathBuf> = BTreeSet::new();

        fn collect_prepass(
            manifest: &Manifest,
            root_manifest: &Manifest,
            is_root_or_member: bool,
            include_dev: bool,
            dev_names: &mut BTreeSet<String>,
            reg_constraints: &mut Vec<RegistryConstraint>,
            visited: &mut BTreeSet<PathBuf>,
        ) -> Result<(), Diagnostic> {
            let canon = std::fs::canonicalize(&manifest.root_dir)
                .unwrap_or_else(|_| manifest.root_dir.clone());
            if !visited.insert(canon) {
                return Ok(());
            }
            if is_root_or_member {
                for dep_name in manifest.dev_dependencies.keys() {
                    dev_names.insert(dep_name.clone());
                }
            }
            let mut deps: Vec<(&String, &DependencySpec)> = manifest.dependencies.iter().collect();
            if include_dev && is_root_or_member {
                deps.extend(manifest.dev_dependencies.iter());
            }
            let pkg_name = manifest.package_name();
            let file_str = manifest.manifest_path.display().to_string();
            for (dep_alias, dep_spec) in deps {
                match &dep_spec.source {
                    DependencySource::Path(rel) => {
                        let dep_mp = manifest.root_dir.join(rel).join(MANIFEST_FILENAME);
                        if dep_mp.is_file() {
                            if let Ok(dm) = Manifest::from_path(&dep_mp) {
                                collect_prepass(
                                    &dm,
                                    root_manifest,
                                    false,
                                    false,
                                    dev_names,
                                    reg_constraints,
                                    visited,
                                )?;
                            }
                        }
                    }
                    DependencySource::Registry {
                        version_req,
                        registry,
                    } => {
                        if let Some(index_url) = manifest
                            .resolve_registry_url(registry.as_deref())
                            .or_else(|| root_manifest.resolve_registry_url(registry.as_deref()))
                        {
                            let req = VersionReq::parse(version_req).map_err(|e| {
                                manifest_err(
                                    &file_str,
                                    format!(
                                        "invalid SemVer constraint `{}` for dependency `{}`: {}",
                                        version_req, dep_alias, e
                                    ),
                                    dep_spec.source_span,
                                )
                            })?;
                            reg_constraints.push(RegistryConstraint {
                                name: dep_alias.clone(),
                                registry_url: index_url.trim_end_matches('/').to_string(),
                                req,
                                req_str: version_req.clone(),
                                requested_by: pkg_name.clone(),
                            });
                        }
                    }
                    DependencySource::Git { .. } => {}
                }
            }
            Ok(())
        }

        collect_prepass(
            &root_manifest,
            &root_manifest,
            true,
            options.include_dev,
            &mut dev_dependency_names,
            &mut root_reg_constraints,
            &mut prepass_visited,
        )?;
        let ws_member_manifests = if is_workspace {
            root_manifest.expand_workspace_members()?
        } else {
            Vec::new()
        };
        for member_mp in &ws_member_manifests {
            if let Ok(mm) = Manifest::from_path(member_mp) {
                collect_prepass(
                    &mm,
                    &root_manifest,
                    true,
                    options.include_dev,
                    &mut dev_dependency_names,
                    &mut root_reg_constraints,
                    &mut prepass_visited,
                )?;
            }
        }

        let solved_registry = if !root_reg_constraints.is_empty() {
            let mut pinned_map: BTreeMap<(String, String), String> = BTreeMap::new();
            if let Some(lock) = existing_lock.as_ref() {
                for lp in &lock.packages {
                    if options.unlocked_packages.contains(&lp.name) {
                        continue;
                    }
                    if let Some(reg_url) = lp.source.strip_prefix("registry+") {
                        let key = (lp.name.clone(), reg_url.trim_end_matches('/').to_string());
                        pinned_map.entry(key).or_insert_with(|| lp.version.clone());
                    }
                }
            }
            let root_file_str = canonical_root_manifest.display().to_string();
            let offline = options.offline;
            match resolve_registry_versions(
                &root_reg_constraints,
                &pinned_map,
                &mut |dep_name, reg_url| {
                    fetch_registry_index_records(
                        dep_name,
                        reg_url,
                        offline,
                        &root_file_str,
                        Span::dummy(),
                    )
                    .map(|(_, recs)| recs)
                    .map_err(|d| d.message.clone())
                },
            ) {
                Ok(sol) => sol,
                Err(err_msg) => {
                    // Only hard-fail if it's a genuine version conflict; offline cache-miss fallback
                    // for already-cached pinned archives is handled per-edge in fetch_registry_dependency.
                    if offline && err_msg.contains("offline mode:") {
                        BTreeMap::new()
                    } else {
                        return Err(manifest_err(
                            &root_file_str,
                            format!("dependency version resolution failed: {}", err_msg),
                            Span::dummy(),
                        )
                        .with_note(
                            "adjust overlapping SemVer constraints in `ichor.toml` or run `ichor pkg update`",
                            None,
                        ));
                    }
                }
            }
        } else {
            BTreeMap::new()
        };

        let ctx = ResolveCtx {
            root_manifest: &root_manifest,
            root_dir: &root_dir,
            root_granted: &root_granted,
            existing_lock: existing_lock.as_ref(),
            options,
            solved_registry,
        };

        fn canonical_package_id(pkg_name: &str, canonical_dir: &Path) -> String {
            format!("{}@{}", pkg_name, canonical_dir.display())
        }

        fn normalize_lexical_path(path: &Path) -> PathBuf {
            use std::path::Component;
            let mut normalized = PathBuf::new();
            for comp in path.components() {
                match comp {
                    Component::Prefix(p) => normalized.push(p.as_os_str()),
                    Component::RootDir => normalized.push(comp.as_os_str()),
                    Component::CurDir => {}
                    Component::ParentDir => {
                        if !normalized.pop() {
                            normalized.push(comp.as_os_str());
                        }
                    }
                    Component::Normal(c) => normalized.push(c),
                }
            }
            normalized
        }

        fn validate_entry_within_root(
            manifest: &Manifest,
            entry: &Path,
        ) -> Result<PathBuf, Diagnostic> {
            let canonical_root = std::fs::canonicalize(&manifest.root_dir)
                .unwrap_or_else(|_| normalize_lexical_path(&manifest.root_dir));
            let joined = canonical_root.join(entry);
            let normalized = normalize_lexical_path(&joined);
            let manifest_file_str = manifest.manifest_path.display().to_string();

            if !normalized.starts_with(&canonical_root) {
                return Err(manifest_err(
                    &manifest_file_str,
                    format!(
                        "`[package].entry` path `{}` resolves outside package root `{}`",
                        entry.display(),
                        canonical_root.display()
                    ),
                    Span::dummy(),
                )
                .with_note(
                    "entry paths must remain inside the package's root directory",
                    None,
                ));
            }

            if let Ok(canon_entry) = std::fs::canonicalize(&joined) {
                if !canon_entry.starts_with(&canonical_root) {
                    return Err(manifest_err(
                        &manifest_file_str,
                        format!(
                            "`[package].entry` path `{}` resolves via symlink to `{}`, outside package root `{}`",
                            entry.display(),
                            canon_entry.display(),
                            canonical_root.display()
                        ),
                        Span::dummy(),
                    )
                    .with_note(
                        "entry paths must remain inside the package's root directory after symlink canonicalization",
                        None,
                    ));
                }
                return Ok(canon_entry);
            }

            // Entry file does not exist yet: verify the deepest existing ancestor does not escape via symlink.
            let mut ancestor_opt = joined.parent();
            while let Some(anc) = ancestor_opt {
                if anc.exists() {
                    if let Ok(canon_anc) = std::fs::canonicalize(anc) {
                        if !canon_anc.starts_with(&canonical_root) {
                            return Err(manifest_err(
                                &manifest_file_str,
                                format!(
                                    "`[package].entry` path `{}` traverses outside package root `{}` via `{}`",
                                    entry.display(),
                                    canonical_root.display(),
                                    canon_anc.display()
                                ),
                                Span::dummy(),
                            )
                            .with_note(
                                "entry paths must remain inside the package's root directory",
                                None,
                            ));
                        }
                    }
                    break;
                }
                ancestor_opt = anc.parent();
            }

            Ok(normalized)
        }

        fn default_entry_file(manifest: &Manifest, is_root: bool) -> Result<PathBuf, Diagnostic> {
            if let Some(pkg) = &manifest.package {
                if let Some(entry) = &pkg.entry {
                    return validate_entry_within_root(manifest, entry);
                }
            }
            let candidates: &[&str] = if is_root {
                &["src/main.ichor", "main.ichor", "src/lib.ichor", "lib.ichor"]
            } else {
                &["src/lib.ichor", "lib.ichor", "src/main.ichor", "main.ichor"]
            };
            for c in candidates {
                let p = manifest.root_dir.join(c);
                if p.is_file() {
                    return Ok(p);
                }
            }
            Ok(manifest.root_dir.join(if is_root {
                "src/main.ichor"
            } else {
                "src/lib.ichor"
            }))
        }

        #[allow(clippy::too_many_arguments)]
        fn visit_pkg(
            manifest: Manifest,
            is_root: bool,
            is_workspace_member: bool,
            override_source_id: Option<String>,
            override_checksum: Option<String>,
            parent_chain: Vec<String>,
            ctx: &ResolveCtx<'_>,
            packages: &mut BTreeMap<String, ResolvedPackage>,
            active: &mut BTreeSet<PathBuf>,
            direct_root_dep_grants: &mut BTreeMap<String, CapabilitySet>,
            direct_root_dep_aliases: &mut BTreeMap<String, BTreeSet<String>>,
        ) -> Result<String, Diagnostic> {
            let canonical_dir = std::fs::canonicalize(&manifest.root_dir)
                .unwrap_or_else(|_| manifest.root_dir.clone());
            if active.contains(&canonical_dir) {
                return Err(manifest_err(
                    &manifest.manifest_path.display().to_string(),
                    format!(
                        "circular package dependency detected involving `{}`",
                        manifest.package_name()
                    ),
                    Span::dummy(),
                )
                .with_note(
                    "break the dependency cycle between the listed packages in `ichor.toml`",
                    None,
                ));
            }
            active.insert(canonical_dir.clone());

            let pkg_name = manifest.package_name();
            let pkg_id = canonical_package_id(&pkg_name, &canonical_dir);
            let pkg_version = manifest
                .package
                .as_ref()
                .map(|p| p.version.clone())
                .unwrap_or_else(|| "0.1.0".to_string());
            let mut direct_deps = BTreeMap::new();

            let mut all_deps: Vec<(&String, &DependencySpec)> =
                manifest.dependencies.iter().collect();
            if ctx.options.include_dev && (is_root || is_workspace_member) {
                all_deps.extend(manifest.dev_dependencies.iter());
            }

            for (dep_alias, dep_spec) in all_deps {
                let manifest_file_str = manifest.manifest_path.display().to_string();
                let is_unlocked = ctx.options.unlocked_packages.contains(dep_alias);
                let (dep_dir, dep_source_id, dep_override_sha) = match &dep_spec.source {
                    DependencySource::Path(rel_path) => {
                        let d = manifest.root_dir.join(rel_path);
                        let rel_from_root = std::fs::canonicalize(&d)
                            .ok()
                            .and_then(|c| c.strip_prefix(ctx.root_dir).ok().map(Path::to_path_buf))
                            .map(|p| {
                                let s = p.display().to_string();
                                if s.is_empty() { ".".to_string() } else { s }
                            })
                            .unwrap_or_else(|| rel_path.display().to_string());
                        (d, format!("path+{}", rel_from_root), None)
                    }
                    DependencySource::Git {
                        url,
                        rev,
                        tag,
                        branch,
                    } => {
                        let git_prefix = format!("git+{}#", url);
                        let locked_rev = if is_unlocked {
                            None
                        } else {
                            ctx.existing_lock.and_then(|l| {
                                l.packages
                                    .iter()
                                    .find(|p| p.name == *dep_alias && p.source.starts_with(&git_prefix))
                                    .or_else(|| {
                                        l.packages
                                            .iter()
                                            .find(|p| p.source.starts_with(&git_prefix))
                                    })
                                    .and_then(|p| p.source.strip_prefix(&git_prefix))
                                    .filter(|r| !r.is_empty())
                            })
                        };
                        let fetched = fetch_git_dependency_with_pinned_rev(
                            dep_alias,
                            url,
                            rev.as_deref(),
                            tag.as_deref(),
                            branch.as_deref(),
                            locked_rev,
                            ctx.options.offline,
                            &manifest_file_str,
                            dep_spec.source_span,
                        )?;
                        (fetched.local_dir, fetched.canonical_source, None)
                    }
                    DependencySource::Registry {
                        version_req,
                        registry,
                    } => {
                        let index_url = manifest
                            .resolve_registry_url(registry.as_deref())
                            .or_else(|| ctx.root_manifest.resolve_registry_url(registry.as_deref()))
                            .ok_or_else(|| {
                                manifest_err(
                                    &manifest_file_str,
                                    format!(
                                        "no registry configured for dependency `{}` (version `{}`)",
                                        dep_alias, version_req
                                    ),
                                    dep_spec.source_span,
                                )
                                .with_note(
                                    "configure `[registries]\ndefault = \"https://...\"` in `ichor.toml` or pass `--registry <url>`",
                                    None,
                                )
                            })?;
                        let norm_reg = index_url.trim_end_matches('/').to_string();
                        let solved_rec = ctx
                            .solved_registry
                            .get(&(dep_alias.clone(), norm_reg.clone()));
                        let reg_source = format!("registry+{}", norm_reg);
                        let locked_pkg = if is_unlocked {
                            None
                        } else {
                            ctx.existing_lock.and_then(|l| {
                                l.packages
                                    .iter()
                                    .find(|p| p.name == *dep_alias && p.source == reg_source)
                                    .or_else(|| l.packages.iter().find(|p| p.name == *dep_alias))
                            })
                        };
                        let pinned_ver = solved_rec
                            .map(|r| r.vers.as_str())
                            .or_else(|| locked_pkg.map(|p| p.version.as_str()));
                        let expected_sha = if ctx.options.locked {
                            locked_pkg
                                .filter(|p| {
                                    pinned_ver.is_none_or(|pv| p.version == pv)
                                })
                                .map(|p| p.checksum.as_str())
                                .filter(|s| !s.is_empty())
                        } else {
                            None
                        };
                        let fetched = fetch_registry_dependency(
                            dep_alias,
                            version_req,
                            &index_url,
                            pinned_ver,
                            expected_sha,
                            ctx.options.offline,
                            &manifest_file_str,
                            dep_spec.source_span,
                        )?;
                        (
                            fetched.local_dir,
                            fetched.canonical_source,
                            Some(fetched.archive_sha256),
                        )
                    }
                };

                let dep_manifest_path = dep_dir.join(MANIFEST_FILENAME);
                if !dep_manifest_path.is_file() {
                    return Err(manifest_err(
                        &manifest_file_str,
                        format!(
                            "dependency `{}` of `{}` has no `{}` at `{}`",
                            dep_alias,
                            pkg_name,
                            MANIFEST_FILENAME,
                            dep_manifest_path.display()
                        ),
                        dep_spec.source_span,
                    )
                    .with_note(
                        format!(
                            "verify the path/source for `{}` in `[dependencies]` of `{}`",
                            dep_alias, manifest_file_str
                        ),
                        None,
                    ));
                }
                let dep_manifest = Manifest::from_path(&dep_manifest_path)?;
                let dep_declared_name = dep_manifest.package_name();
                let mut child_chain = parent_chain.clone();
                child_chain.push(pkg_name.clone());
                let resolved_child_id = visit_pkg(
                    dep_manifest,
                    false,
                    false,
                    Some(dep_source_id),
                    dep_override_sha,
                    child_chain,
                    ctx,
                    packages,
                    active,
                    direct_root_dep_grants,
                    direct_root_dep_aliases,
                )?;
                if is_root {
                    direct_root_dep_grants
                        .entry(resolved_child_id.clone())
                        .or_default()
                        .union_with(&dep_spec.grants);
                    direct_root_dep_aliases
                        .entry(dep_alias.clone())
                        .or_default()
                        .insert(resolved_child_id.clone());
                    direct_root_dep_aliases
                        .entry(dep_declared_name)
                        .or_default()
                        .insert(resolved_child_id.clone());
                }
                direct_deps.insert(dep_alias.clone(), resolved_child_id);
            }

            let granted = if is_root {
                ctx.root_granted.clone()
            } else if is_workspace_member {
                let mut mg = CapabilitySet::allow_all();
                if let Some(pkg) = &manifest.package {
                    if let Some((b, _)) = pkg.explicit_unsafe {
                        mg.allow_unsafe = b;
                    }
                    if let Some((b, _)) = pkg.explicit_ffi {
                        mg.allow_ffi = b;
                    }
                    if let Some((caps, _)) = &pkg.explicit_caps {
                        mg.caps = caps.clone();
                    }
                    if let Some((tcaps, _)) = &pkg.explicit_test_caps {
                        mg.test_caps = tcaps.clone();
                    }
                }
                mg
            } else {
                // Default-deny; explicit root grants are bound by canonical identity in Phase 2.
                CapabilitySet::deny_all()
            };

            let raw_entry = default_entry_file(&manifest, is_root || is_workspace_member)?;
            let entry_file = std::fs::canonicalize(&raw_entry).unwrap_or(raw_entry);

            // Discover lib, bin, and example targets deterministically.
            let mut lib_target: Option<PathBuf> = None;
            for cand in ["src/lib.ichor", "lib.ichor"] {
                let p = manifest.root_dir.join(cand);
                if p.is_file() {
                    lib_target = Some(std::fs::canonicalize(&p).unwrap_or(p));
                    break;
                }
            }

            let mut bin_targets: Vec<TargetSpec> = Vec::new();
            let mut seen_bin_names: BTreeSet<String> = BTreeSet::new();
            let mut seen_bin_paths: BTreeSet<PathBuf> = BTreeSet::new();
            let mut example_targets: Vec<TargetSpec> = Vec::new();
            let mut seen_example_names: BTreeSet<String> = BTreeSet::new();

            if let Some(pkg) = &manifest.package {
                // 1. Explicit `[[bin]]` targets
                for b in &pkg.bins {
                    let validated = validate_entry_within_root(&manifest, &b.path)?;
                    let canon = std::fs::canonicalize(&validated).unwrap_or(validated);
                    if seen_bin_names.insert(b.name.clone()) {
                        seen_bin_paths.insert(canon.clone());
                        bin_targets.push(TargetSpec {
                            name: b.name.clone(),
                            path: canon,
                        });
                    }
                }
                // 2. Explicit `[[example]]` targets
                for ex in &pkg.examples {
                    let validated = validate_entry_within_root(&manifest, &ex.path)?;
                    let canon = std::fs::canonicalize(&validated).unwrap_or(validated);
                    if seen_example_names.insert(ex.name.clone()) {
                        example_targets.push(TargetSpec {
                            name: ex.name.clone(),
                            path: canon,
                        });
                    }
                }
                // 3. Explicit legacy `entry` field (backward compatibility)
                if let Some(entry_rel) = &pkg.entry {
                    let validated = validate_entry_within_root(&manifest, entry_rel)?;
                    let canon = std::fs::canonicalize(&validated).unwrap_or(validated);
                    let fname = canon.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    if fname == "lib.ichor" {
                        if lib_target.is_none() && canon.is_file() {
                            lib_target = Some(canon);
                        }
                    } else if canon.is_file()
                        && !seen_bin_paths.contains(&canon)
                        && !seen_bin_names.contains(&pkg_name)
                    {
                        seen_bin_names.insert(pkg_name.clone());
                        seen_bin_paths.insert(canon.clone());
                        bin_targets.push(TargetSpec {
                            name: pkg_name.clone(),
                            path: canon,
                        });
                    }
                }
            }

            // 4. Conventional `src/main.ichor` / `main.ichor`
            for cand in ["src/main.ichor", "main.ichor"] {
                let p = manifest.root_dir.join(cand);
                if p.is_file() {
                    let canon = std::fs::canonicalize(&p).unwrap_or(p);
                    if !seen_bin_paths.contains(&canon) && !seen_bin_names.contains(&pkg_name) {
                        seen_bin_names.insert(pkg_name.clone());
                        seen_bin_paths.insert(canon.clone());
                        bin_targets.push(TargetSpec {
                            name: pkg_name.clone(),
                            path: canon,
                        });
                    }
                    break;
                }
            }

            // 5. Auto-discover `src/bin/*.ichor`
            let src_bin_dir = manifest.root_dir.join("src").join("bin");
            if src_bin_dir.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&src_bin_dir) {
                    let mut discovered: Vec<(String, PathBuf)> = Vec::new();
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("ichor") {
                            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) {
                                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                                discovered.push((stem, canon));
                            }
                        }
                    }
                    discovered.sort_by(|a, b| a.0.cmp(&b.0));
                    for (bname, bpath) in discovered {
                        if !seen_bin_names.contains(&bname) && !seen_bin_paths.contains(&bpath) {
                            seen_bin_names.insert(bname.clone());
                            seen_bin_paths.insert(bpath.clone());
                            bin_targets.push(TargetSpec {
                                name: bname,
                                path: bpath,
                            });
                        }
                    }
                }
            }

            // 6. Auto-discover `examples/*.ichor`
            let examples_dir = manifest.root_dir.join("examples");
            if examples_dir.is_dir() {
                if let Ok(rd) = std::fs::read_dir(&examples_dir) {
                    let mut discovered: Vec<(String, PathBuf)> = Vec::new();
                    for entry in rd.flatten() {
                        let p = entry.path();
                        if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("ichor") {
                            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) {
                                let canon = std::fs::canonicalize(&p).unwrap_or(p);
                                discovered.push((stem, canon));
                            }
                        }
                    }
                    discovered.sort_by(|a, b| a.0.cmp(&b.0));
                    for (ename, epath) in discovered {
                        if seen_example_names.insert(ename.clone()) {
                            example_targets.push(TargetSpec {
                                name: ename,
                                path: epath,
                            });
                        }
                    }
                }
            }

            let requested = manifest.requested_capabilities();

            let source_id = override_source_id.unwrap_or_else(|| {
                canonical_dir
                    .strip_prefix(ctx.root_dir)
                    .map(|p| {
                        let s = p.display().to_string();
                        if s.is_empty() {
                            ".".to_string()
                        } else {
                            format!("path+{}", s)
                        }
                    })
                    .unwrap_or_else(|_| canonical_dir.display().to_string())
            });

            let checksum = if let Some(cs) = override_checksum {
                cs
            } else if is_local_package_source(&source_id) {
                String::new()
            } else {
                sha256_directory(&canonical_dir)
                    .unwrap_or_else(|_| "sha256:0000000000000000000000000000000000000000000000000000000000000000".to_string())
            };

            if let Some(existing) = packages.get_mut(&pkg_id) {
                if is_root {
                    existing.is_root = true;
                    existing.granted = granted;
                } else if is_workspace_member && !existing.is_workspace_member {
                    existing.is_workspace_member = true;
                    existing.granted = granted;
                }
                if parent_chain.len() < existing.parent_chain.len() {
                    existing.parent_chain = parent_chain;
                }
            } else {
                packages.insert(
                    pkg_id.clone(),
                    ResolvedPackage {
                        id: pkg_id.clone(),
                        name: pkg_name,
                        version: pkg_version,
                        root_dir: canonical_dir.clone(),
                        manifest_path: manifest.manifest_path.clone(),
                        entry_file,
                        lib_target,
                        bin_targets,
                        example_targets,
                        is_root,
                        is_workspace_member,
                        source_id,
                        checksum,
                        parent_chain,
                        direct_deps,
                        requested,
                        granted,
                    },
                );
            }

            active.remove(&canonical_dir);
            Ok(pkg_id)
        }

        // If root has `[package]`, visit root package.
        if root_manifest.package.is_some() {
            let root_id = visit_pkg(
                root_manifest.clone(),
                true,
                is_workspace,
                Some(".".to_string()),
                None,
                Vec::new(),
                &ctx,
                &mut packages,
                &mut active,
                &mut direct_root_dep_grants,
                &mut direct_root_dep_aliases,
            )?;
            if is_workspace {
                workspace_members.push(root_id);
            }
        }

        // If root has `[workspace]`, expand and visit every workspace member.
        if is_workspace {
            for member_mp in ws_member_manifests {
                let member_manifest = Manifest::from_path(&member_mp)?;
                let member_id = visit_pkg(
                    member_manifest,
                    false,
                    true,
                    None,
                    None,
                    vec![root_name.clone()],
                    &ctx,
                    &mut packages,
                    &mut active,
                    &mut direct_root_dep_grants,
                    &mut direct_root_dep_aliases,
                )?;
                if !workspace_members.contains(&member_id) {
                    workspace_members.push(member_id);
                }
            }
        }

        // Phase 2: Bind explicit root capability grants by canonical package identity.
        // 1. Direct root `[dependencies]` / `[dev-dependencies]` inline grants apply strictly
        //    to the exact resolved direct dependency package.
        for (dep_id, grants) in &direct_root_dep_grants {
            if let Some(pkg) = packages.get_mut(dep_id) {
                pkg.granted.union_with(grants);
            }
        }

        // 2. Named root `[capabilities.<pkg>]` and `[grants.<pkg>]` grants:
        //    - If `<pkg>` unambiguously identifies a direct root dependency (by alias or name),
        //      bind ONLY to that direct dependency so colliding transitive deps never inherit it.
        //    - Otherwise, if `<pkg>` unambiguously identifies a single package in the graph,
        //      bind to that unique package.
        //    - If `<pkg>` is ambiguous across multiple colliding packages, refuse grant inheritance.
        for (grant_name, grants) in &root_named_grants {
            if let Some(direct_ids) = direct_root_dep_aliases.get(grant_name) {
                if direct_ids.len() == 1 {
                    if let Some(only_id) = direct_ids.iter().next() {
                        if let Some(pkg) = packages.get_mut(only_id) {
                            pkg.granted.union_with(grants);
                        }
                    }
                }
                continue;
            }

            let matching_ids: Vec<String> = packages
                .iter()
                .filter(|(id, pkg)| {
                    *id == grant_name || pkg.name == *grant_name || pkg.source_id == *grant_name
                })
                .map(|(id, _)| id.clone())
                .collect();
            if matching_ids.len() == 1 {
                if let Some(pkg) = packages.get_mut(&matching_ids[0]) {
                    pkg.granted.union_with(grants);
                }
            }
        }

        Ok(PackageGraph {
            root_name,
            root_dir,
            root_manifest_path: canonical_root_manifest,
            is_workspace,
            workspace_members,
            toolchain_version,
            build_linker,
            include_dev: options.include_dev,
            dev_dependency_names,
            packages,
        })
    }

    pub fn root_package(&self) -> Option<&ResolvedPackage> {
        self.packages.values().find(|p| p.is_root)
    }

    /// Finds a workspace member or root package by declared name.
    pub fn find_package_by_name(&self, name: &str) -> Option<&ResolvedPackage> {
        if self.is_workspace {
            for id in &self.workspace_members {
                if let Some(pkg) = self.packages.get(id) {
                    if pkg.name == name {
                        return Some(pkg);
                    }
                }
            }
        }
        if let Some(root) = self.root_package() {
            if root.name == name {
                return Some(root);
            }
        }
        self.packages.values().find(|p| p.name == name)
    }

    /// Looks up a package by canonical package ID first, falling back to an unambiguous
    /// declared package name match (preferring root/direct packages if a unique match exists).
    pub fn get_package(&self, id_or_name: &str) -> Option<&ResolvedPackage> {
        if let Some(pkg) = self.packages.get(id_or_name) {
            return Some(pkg);
        }
        let matches: Vec<&ResolvedPackage> = self
            .packages
            .values()
            .filter(|p| p.name == id_or_name)
            .collect();
        if matches.len() == 1 {
            return Some(matches[0]);
        }
        matches
            .into_iter()
            .find(|p| p.is_root || p.is_workspace_member || !p.is_transitive())
    }

    /// Finds which resolved package owns `file_path` (by longest canonical directory prefix match).
    pub fn owner_of_file(&self, file_path: &Path) -> Option<&ResolvedPackage> {
        let canonical =
            std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
        let mut best: Option<&ResolvedPackage> = None;
        let mut best_len = 0usize;
        for pkg in self.packages.values() {
            if canonical.starts_with(&pkg.root_dir) {
                let len = pkg.root_dir.as_os_str().len();
                if len >= best_len {
                    best = Some(pkg);
                    best_len = len;
                }
            }
        }
        best
    }

    /// Resolves a module import like `["dep_pkg", "submod"]` or `["dep_pkg"]` from `current_file`
    /// using the direct dependencies of `current_file`'s owning package.
    pub fn resolve_dependency_import(
        &self,
        current_file: &Path,
        module_path: &[String],
    ) -> Option<PathBuf> {
        let first = module_path.first()?;
        let owner = self.owner_of_file(current_file)?;
        let dep_pkg_name = owner.direct_deps.get(first)?;
        let dep_pkg = self.packages.get(dep_pkg_name)?;

        if module_path.len() == 1 {
            if dep_pkg.entry_file.is_file() {
                return Some(dep_pkg.entry_file.clone());
            }
        } else {
            let mut rel = PathBuf::new();
            for seg in &module_path[1..] {
                rel.push(seg);
            }
            rel.set_extension("ichor");
            let in_src = dep_pkg.root_dir.join("src").join(&rel);
            if in_src.is_file() {
                if let Ok(canon) = std::fs::canonicalize(&in_src) {
                    if canon.starts_with(&dep_pkg.root_dir) {
                        return Some(canon);
                    }
                }
            }
            let in_root = dep_pkg.root_dir.join(&rel);
            if in_root.is_file() {
                if let Ok(canon) = std::fs::canonicalize(&in_root) {
                    if canon.starts_with(&dep_pkg.root_dir) {
                        return Some(canon);
                    }
                }
            }
        }
        None
    }
}

/// Discovers the nearest ancestor `ichor.toml` starting from `start_path` (a file or directory).
pub fn discover_manifest(start_path: &Path) -> Option<PathBuf> {
    let mut dir = if start_path.is_file() {
        start_path.parent()?.to_path_buf()
    } else {
        start_path.to_path_buf()
    };
    loop {
        let candidate = dir.join(MANIFEST_FILENAME);
        if candidate.is_file() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Discovers an enclosing workspace `ichor.toml` in a strict parent directory of `pkg_dir`.
pub fn discover_enclosing_workspace(pkg_dir: &Path) -> Option<PathBuf> {
    let mut dir = pkg_dir.parent()?.to_path_buf();
    loop {
        let candidate = dir.join(MANIFEST_FILENAME);
        if candidate.is_file() {
            if let Ok(m) = Manifest::from_path(&candidate) {
                if m.is_workspace() {
                    return Some(candidate);
                }
            }
        }
        if !dir.pop() {
            return None;
        }
    }
}

/// Entry in `ichor.lock` pinning a resolved package, its SHA-256 digest, and approved capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockPackage {
    pub name: String,
    pub version: String,
    pub is_root: bool,
    pub source: String,
    pub checksum: String,
    pub dependencies: Vec<String>,
    pub granted_unsafe: bool,
    pub granted_ffi: bool,
    pub granted_caps: Vec<String>,
    pub granted_test_caps: Vec<String>,
}

/// Deterministic content-addressed lockfile (`ichor.lock`) recording resolved packages,
/// SHA-256 digests, and approved capability grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    pub version: u32,
    pub toolchain: Option<String>,
    pub packages: Vec<LockPackage>,
}

impl Lockfile {
    pub fn from_graph(graph: &PackageGraph) -> Self {
        let mut packages = Vec::new();
        for pkg in graph.packages.values() {
            let mut deps: Vec<String> = pkg
                .direct_deps
                .values()
                .map(|dep_id| {
                    graph
                        .packages
                        .get(dep_id)
                        .map(|d| d.name.clone())
                        .unwrap_or_else(|| dep_id.clone())
                })
                .collect();
            deps.sort();
            deps.dedup();
            packages.push(LockPackage {
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                is_root: pkg.is_root,
                source: pkg.source_id.clone(),
                checksum: pkg.checksum.clone(),
                dependencies: deps,
                granted_unsafe: pkg.granted.allow_unsafe,
                granted_ffi: pkg.granted.allow_ffi,
                granted_caps: pkg
                    .granted
                    .caps
                    .iter()
                    .map(|c| c.as_str().to_string())
                    .collect(),
                granted_test_caps: pkg
                    .granted
                    .test_caps
                    .iter()
                    .map(|c| c.as_str().to_string())
                    .collect(),
            });
        }
        Lockfile {
            version: 2,
            toolchain: graph.toolchain_version.clone(),
            packages,
        }
    }

    pub fn to_toml_string(&self) -> String {
        let mut out = String::from(
            "# Auto-generated by Ichor — records resolved packages, SHA-256 digests, and approved capability grants.\n",
        );
        out.push_str(&format!("version = {}\n", self.version));
        if let Some(tc) = &self.toolchain {
            out.push_str(&format!("toolchain = \"{}\"\n", tc));
        }
        for pkg in &self.packages {
            out.push_str("\n[[package]]\n");
            out.push_str(&format!("name = \"{}\"\n", pkg.name));
            out.push_str(&format!("version = \"{}\"\n", pkg.version));
            out.push_str(&format!("is_root = {}\n", pkg.is_root));
            out.push_str(&format!("source = \"{}\"\n", pkg.source));
            if !pkg.checksum.is_empty() {
                out.push_str(&format!("checksum = \"{}\"\n", pkg.checksum));
            }
            if !pkg.dependencies.is_empty() {
                let dep_list: Vec<String> = pkg
                    .dependencies
                    .iter()
                    .map(|d| format!("\"{}\"", d))
                    .collect();
                out.push_str(&format!("dependencies = [{}]\n", dep_list.join(", ")));
            }
            out.push_str(&format!("granted_unsafe = {}\n", pkg.granted_unsafe));
            out.push_str(&format!("granted_ffi = {}\n", pkg.granted_ffi));
            let caps_list: Vec<String> = pkg
                .granted_caps
                .iter()
                .map(|c| format!("\"{}\"", c))
                .collect();
            out.push_str(&format!("granted_caps = [{}]\n", caps_list.join(", ")));
            if !pkg.granted_test_caps.is_empty() {
                let tcaps_list: Vec<String> = pkg
                    .granted_test_caps
                    .iter()
                    .map(|c| format!("\"{}\"", c))
                    .collect();
                out.push_str(&format!(
                    "granted_test_caps = [{}]\n",
                    tcaps_list.join(", ")
                ));
            }
        }
        out
    }

    pub fn parse(source: &str, path: &Path) -> Result<Self, Diagnostic> {
        let file_str = path.display().to_string();
        let doc = parse_toml(source, &file_str)?;
        let version = doc
            .tables
            .get("")
            .and_then(|t| t.get("version"))
            .and_then(|v| v.as_int())
            .map(|n| n as u32)
            .unwrap_or(1);
        if version == 0 || version > 2 {
            return Err(manifest_err(
                &file_str,
                format!(
                    "unsupported `ichor.lock` version `{}` (this toolchain supports lockfile versions 1 and 2)",
                    version
                ),
                Span::dummy(),
            )
            .with_note(
                "upgrade Ichor to a newer toolchain or regenerate `ichor.lock` with `ichor pkg lock`",
                None,
            ));
        }
        let toolchain = doc
            .tables
            .get("")
            .and_then(|t| t.get("toolchain"))
            .and_then(|v| v.as_str())
            .map(str::to_string);

        let mut packages = Vec::new();
        if let Some(entries) = doc.array_tables.get("package") {
            for tbl in entries {
                let name = tbl
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let version = tbl
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("0.1.0")
                    .to_string();
                let is_root = tbl
                    .get("is_root")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let source = tbl
                    .get("source")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".")
                    .to_string();
                let checksum = tbl
                    .get("checksum")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let dependencies = tbl
                    .get("dependencies")
                    .and_then(|v| v.as_str_array())
                    .map(|v| v.into_iter().map(|(s, _)| s).collect())
                    .unwrap_or_default();
                let granted_unsafe = tbl
                    .get("granted_unsafe")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let granted_ffi = tbl
                    .get("granted_ffi")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let granted_caps = tbl
                    .get("granted_caps")
                    .and_then(|v| v.as_str_array())
                    .map(|v| v.into_iter().map(|(s, _)| s).collect())
                    .unwrap_or_default();
                let granted_test_caps = tbl
                    .get("granted_test_caps")
                    .and_then(|v| v.as_str_array())
                    .map(|v| v.into_iter().map(|(s, _)| s).collect())
                    .unwrap_or_default();
                packages.push(LockPackage {
                    name,
                    version,
                    is_root,
                    source,
                    checksum,
                    dependencies,
                    granted_unsafe,
                    granted_ffi,
                    granted_caps,
                    granted_test_caps,
                });
            }
        }
        Ok(Lockfile {
            version,
            toolchain,
            packages,
        })
    }

    /// Verifies that this lockfile matches `graph` (no missing/extra packages, matching
    /// `(name, version, source)` tuples, capability grants, and SHA-256 hashes for
    /// registry and Git dependencies; local root/workspace/path sources do not require
    /// directory content hashes).
    pub fn verify(&self, graph: &PackageGraph, lock_path: &Path) -> Result<(), Vec<Diagnostic>> {
        let file_str = lock_path.display().to_string();
        let current = Lockfile::from_graph(graph);
        let mut diags = Vec::new();

        let locked_map: BTreeMap<(&str, &str, &str), &LockPackage> = self
            .packages
            .iter()
            .map(|p| ((p.name.as_str(), p.version.as_str(), p.source.as_str()), p))
            .collect();
        let current_map: BTreeMap<(&str, &str, &str), &LockPackage> = current
            .packages
            .iter()
            .map(|p| ((p.name.as_str(), p.version.as_str(), p.source.as_str()), p))
            .collect();

        let mut matched_or_reported_locked: BTreeSet<(&str, &str, &str)> = BTreeSet::new();

        for (key, cur) in &current_map {
            match locked_map.get(key) {
                None => {
                    // Check if an unmatched locked entry exists with the same `(name, source)` (version drift)
                    // or same `(name, version)` (source/revision drift) to produce targeted diagnostics.
                    let same_name_source = locked_map.iter().find(|(lk, lp)| {
                        !current_map.contains_key(*lk)
                            && !matched_or_reported_locked.contains(*lk)
                            && lp.name == cur.name
                            && lp.source == cur.source
                    });
                    let same_name_version = locked_map.iter().find(|(lk, lp)| {
                        !current_map.contains_key(*lk)
                            && !matched_or_reported_locked.contains(*lk)
                            && lp.name == cur.name
                            && lp.version == cur.version
                    });

                    if let Some((lk, locked)) = same_name_source {
                        matched_or_reported_locked.insert(*lk);
                        diags.push(
                            manifest_err(
                                &file_str,
                                format!(
                                    "lockfile drift for package `{}`: `ichor.lock` pins version `{}`, but resolved version is `{}`",
                                    cur.name, locked.version, cur.version
                                ),
                                Span::dummy(),
                            )
                            .with_note(
                                "run `ichor pkg lock` to update `ichor.lock` or restore the pinned version in `ichor.toml`",
                                None,
                            ),
                        );
                    } else if let Some((lk, locked)) = same_name_version {
                        matched_or_reported_locked.insert(*lk);
                        diags.push(
                            manifest_err(
                                &file_str,
                                format!(
                                    "lockfile drift for package `{}`: `ichor.lock` pins source `{}`, but manifest resolves `{}`",
                                    cur.name, locked.source, cur.source
                                ),
                                Span::dummy(),
                            )
                            .with_note(
                                "run `ichor pkg lock` to regenerate `ichor.lock` after changing dependency sources or Git revisions",
                                None,
                            ),
                        );
                    } else {
                        diags.push(
                            manifest_err(
                                &file_str,
                                format!(
                                    "lockfile drift: package `{}` v{} is in `ichor.toml` but missing from `ichor.lock`",
                                    cur.name, cur.version
                                ),
                                Span::dummy(),
                            )
                            .with_note(
                                "run `ichor pkg lock` to update `ichor.lock` and commit the updated lockfile",
                                None,
                            ),
                        );
                    }
                }
                Some(locked) => {
                    matched_or_reported_locked.insert(*key);
                    if !is_local_package_source(&cur.source) && locked.checksum != cur.checksum {
                        diags.push(
                            manifest_err(
                                &file_str,
                                format!(
                                    "SHA-256 checksum mismatch for package `{}` v{}: `ichor.lock` expects `{}`, but artifact has `{}`",
                                    cur.name, cur.version, locked.checksum, cur.checksum
                                ),
                                Span::dummy(),
                            )
                            .with_note(
                                format!(
                                    "artifact for `{}` was modified or corrupted; run `ichor pkg fetch` to re-fetch or `ichor pkg lock` to accept the new checksum",
                                    cur.name
                                ),
                                None,
                            ),
                        );
                    }
                    if locked.granted_caps != cur.granted_caps
                        || locked.granted_test_caps != cur.granted_test_caps
                        || locked.granted_unsafe != cur.granted_unsafe
                        || locked.granted_ffi != cur.granted_ffi
                    {
                        diags.push(
                            manifest_err(
                                &file_str,
                                format!(
                                    "capability grant drift for package `{}`: grants in `ichor.toml` differ from `ichor.lock`",
                                    cur.name
                                ),
                                Span::dummy(),
                            )
                            .with_note(
                                "run `ichor pkg audit --write-lock` or `ichor pkg lock` to update approved capability grants in `ichor.lock`",
                                None,
                            ),
                        );
                    }
                }
            }
        }

        // When `graph.include_dev` is false (normal build/check/run), dev-dependencies and their
        // transitive closure recorded by `ichor pkg lock` are intentionally excluded from `graph`.
        let mut dev_closure: BTreeSet<&str> = BTreeSet::new();
        if !graph.include_dev && !graph.dev_dependency_names.is_empty() {
            let mut queue: Vec<&str> = graph
                .dev_dependency_names
                .iter()
                .map(String::as_str)
                .collect();
            while let Some(dname) = queue.pop() {
                if !dev_closure.insert(dname) {
                    continue;
                }
                for lp in &self.packages {
                    if lp.name == dname {
                        for child in &lp.dependencies {
                            if !dev_closure.contains(child.as_str()) {
                                queue.push(child.as_str());
                            }
                        }
                    }
                }
            }
        }

        for key @ (name, _version, _source) in locked_map.keys() {
            if !current_map.contains_key(key) && !matched_or_reported_locked.contains(key) {
                if !graph.include_dev && dev_closure.contains(*name) {
                    continue;
                }
                diags.push(
                    manifest_err(
                        &file_str,
                        format!(
                            "lockfile drift: package `{}` is pinned in `ichor.lock` but no longer referenced by `ichor.toml`",
                            name
                        ),
                        Span::dummy(),
                    )
                    .with_note("run `ichor pkg lock` to prune stale entries from `ichor.lock`", None),
                );
            }
        }

        if diags.is_empty() {
            Ok(())
        } else {
            Err(diags)
        }
    }
}

/// Formats a human-readable capability audit report for `ichor audit` / `ichor pkg audit`.
pub fn format_audit_report(graph: &PackageGraph) -> String {
    let mut out = String::new();
    let kind = if graph.is_workspace {
        "workspace"
    } else {
        "root package"
    };
    out.push_str(&format!(
        "Ichor Capability Audit — {} `{}` ({})\n",
        kind,
        graph.root_name,
        graph.root_manifest_path.display()
    ));
    out.push_str("============================================================\n");
    for pkg in graph.packages.values() {
        let role = if pkg.is_root {
            "root".to_string()
        } else if pkg.is_workspace_member {
            "workspace-member".to_string()
        } else if pkg.is_transitive() {
            format!("transitive via {}", pkg.parent_chain[1..].join(" -> "))
        } else {
            "direct".to_string()
        };
        let caps_str: Vec<&str> = pkg.granted.caps.iter().map(|c| c.display_name()).collect();
        let test_caps_str: Vec<&str> = pkg
            .granted
            .test_caps
            .iter()
            .map(|c| c.display_name())
            .collect();
        out.push_str(&format!(
            "  {} v{} [{}] ({})\n    granted: unsafe={}, allow_ffi={}, caps=[{}]",
            pkg.name,
            pkg.version,
            role,
            pkg.source_id,
            pkg.granted.allow_unsafe,
            pkg.granted.allow_ffi,
            caps_str.join(", ")
        ));
        if !test_caps_str.is_empty() {
            out.push_str(&format!(", test_caps=[{}]", test_caps_str.join(", ")));
        }
        out.push('\n');
        if !pkg.is_root && !pkg.is_workspace_member && !pkg.requested.is_empty() {
            let req_caps: Vec<&str> = pkg.requested.caps.iter().map(|c| c.display_name()).collect();
            let req_tcaps: Vec<&str> = pkg
                .requested
                .test_caps
                .iter()
                .map(|c| c.display_name())
                .collect();
            out.push_str(&format!(
                "    requested: unsafe={}, allow_ffi={}, caps=[{}]",
                pkg.requested.allow_unsafe,
                pkg.requested.allow_ffi,
                req_caps.join(", ")
            ));
            if !req_tcaps.is_empty() {
                out.push_str(&format!(", test_caps=[{}]", req_tcaps.join(", ")));
            }
            out.push('\n');
        }
    }
    let violations = check_manifest_capability_grants(graph);
    if violations.is_empty() {
        out.push_str("Status: OK (all manifest capability requests satisfied)\n");
    } else {
        out.push_str(&format!(
            "Status: DENIED ({} ungranted capability request(s))\n",
            violations.len()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_with_capabilities_and_dependencies() {
        let toml = r#"
[package]
name = "demo_app"
version = "0.2.0"

[dependencies]
safe_lib = { path = "deps/safe_lib" }
fast_ffi = { path = "deps/fast_ffi", unsafe = true, allow_ffi = true, caps = ["fs", "clock"] }

[capabilities.deep_dep]
allow_unsafe = true
caps = ["net"]
"#;
        let m = Manifest::parse(toml, Path::new("/tmp/demo/ichor.toml")).expect("parse manifest");
        let pkg = m.package.as_ref().unwrap();
        assert_eq!(pkg.name, "demo_app");
        assert_eq!(pkg.version, "0.2.0");
        assert!(!m.dependencies["safe_lib"].grants.allow_unsafe);
        assert!(!m.dependencies["safe_lib"].grants.allow_ffi);
        assert!(m.dependencies["safe_lib"].grants.caps.is_empty());

        let ffi_grants = &m.dependencies["fast_ffi"].grants;
        assert!(ffi_grants.allow_unsafe);
        assert!(ffi_grants.allow_ffi);
        assert!(ffi_grants.caps.contains(&HostCapability::Fs));
        assert!(ffi_grants.caps.contains(&HostCapability::Clock));

        let deep_grants = &m.capability_grants["deep_dep"];
        assert!(deep_grants.allow_unsafe);
        assert!(!deep_grants.allow_ffi);
        assert!(deep_grants.caps.contains(&HostCapability::Net));
    }

    #[test]
    fn parses_unified_workspace_grants_toolchain_and_10_capabilities() {
        let toml = r#"
[workspace]
members = [
    "pkg/**",
    "apps/*",
]
exclude = ["pkg/experimental"]

[toolchain]
version = "0.1.0"
channel = "stable"

[registries]
default = "http://127.0.0.1:8080"

[grants]
http-client = [".Net", ".Clock"]
runner = { caps = [".Fs", ".Process", ".Env", ".Stdio", ".Tty", ".Random", ".Db", ".Scheduler"], test_caps = [".Fs"] }
"#;
        let m = Manifest::parse(toml, Path::new("/tmp/ws/ichor.toml")).expect("parse workspace");
        assert!(m.is_workspace());
        assert!(m.package.is_none());
        let ws = m.workspace.as_ref().unwrap();
        assert_eq!(ws.members, vec!["pkg/**", "apps/*"]);
        assert_eq!(ws.exclude, vec!["pkg/experimental"]);
        assert_eq!(m.toolchain.as_ref().unwrap().version, "0.1.0");
        assert_eq!(
            m.registries.get("default").map(String::as_str),
            Some("http://127.0.0.1:8080")
        );
        assert!(m.capability_grants["http-client"]
            .caps
            .contains(&HostCapability::Net));
        assert!(m.capability_grants["http-client"]
            .caps
            .contains(&HostCapability::Clock));
        assert_eq!(m.capability_grants["runner"].caps.len(), 8);
        assert!(m.capability_grants["runner"]
            .test_caps
            .contains(&HostCapability::Fs));
    }

    #[test]
    fn rejects_unknown_manifest_field_with_span() {
        let toml = "[package]\nname = \"bad\"\nunknown_field = \"oops\"\n";
        let err = Manifest::parse(toml, Path::new("/tmp/bad/ichor.toml")).unwrap_err();
        assert_eq!(err.code, "E0504");
        assert!(err.message.contains("unknown field `unknown_field`"));
        assert!(err.span.start > 0);
    }

    #[test]
    fn rejects_unknown_host_capability() {
        let toml = r#"
[package]
name = "bad_cap"
caps = ["telepathy"]
"#;
        let err = Manifest::parse(toml, Path::new("/tmp/bad/ichor.toml")).unwrap_err();
        assert_eq!(err.code, "E0504");
        assert!(err.message.contains("unknown host capability `telepathy`"));
    }

    #[test]
    fn glob_matcher_handles_nested_double_star_and_single_star() {
        assert!(glob_match("pkg/**", "pkg/core"));
        assert!(glob_match("pkg/**", "pkg/net/http"));
        assert!(!glob_match("pkg/*", "pkg/net/http"));
        assert!(glob_match("apps/*", "apps/cli"));
        assert!(!glob_match("apps/*", "apps/cli/sub"));
    }

    #[test]
    fn lockfile_roundtrips_cleanly() {
        let lock = Lockfile {
            version: 1,
            toolchain: Some("0.1.0".into()),
            packages: vec![LockPackage {
                name: "app".into(),
                version: "0.1.0".into(),
                is_root: true,
                source: ".".into(),
                checksum: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    .into(),
                dependencies: vec!["http-client".into()],
                granted_unsafe: true,
                granted_ffi: true,
                granted_caps: vec!["fs".into(), "net".into()],
                granted_test_caps: vec!["clock".into()],
            }],
        };
        let rendered = lock.to_toml_string();
        let parsed = Lockfile::parse(&rendered, Path::new("ichor.lock")).expect("parse lockfile");
        assert_eq!(parsed, lock);
    }

    #[test]
    fn intrinsic_required_capability_maps_real_sys_intrinsics_accurately() {
        for fs_intrinsic in [
            "sys_open",
            "sys_open_bytes",
            "sys_open_temp",
            "sys_unlink_bytes",
            "sys_close",
            "sys_file_size",
            "sys_ftruncate",
            "sys_pread",
            "sys_pwrite",
            "sys_read",
            "sys_write",
            "sys_readv",
            "sys_writev",
            "sys_mmap_ro",
            "sys_munmap",
        ] {
            assert_eq!(
                intrinsic_required_capability(fs_intrinsic),
                Some(HostCapability::Fs),
                "expected Fs for {}",
                fs_intrinsic
            );
        }
        assert_eq!(
            intrinsic_required_capability("sys_monotonic_ns"),
            Some(HostCapability::Clock)
        );
        assert_eq!(
            intrinsic_required_capability("sys_pipe_create"),
            Some(HostCapability::Io)
        );
        assert_eq!(
            intrinsic_required_capability("sys_splice"),
            Some(HostCapability::Io)
        );
        assert_eq!(
            intrinsic_required_capability("sys_socketpair_create"),
            Some(HostCapability::Net)
        );
        assert_eq!(intrinsic_required_capability("mem_alloc"), None);
    }

    #[test]
    fn parses_bin_and_example_array_tables_and_rejects_unknown_keys() {
        let toml = r#"
[package]
name = "multi"
version = "0.1.0"

[[bin]]
name = "cli"
path = "src/cli.ichor"

[[bin]]
name = "worker"
path = "src/worker.ichor"

[[example]]
name = "hello"
path = "examples/hello.ichor"
"#;
        let m = Manifest::parse(toml, Path::new("/tmp/multi/ichor.toml")).expect("parse manifest");
        let pkg = m.package.as_ref().expect("package");
        assert_eq!(pkg.bins.len(), 2);
        assert_eq!(pkg.bins[0].name, "cli");
        assert_eq!(pkg.bins[0].path, PathBuf::from("src/cli.ichor"));
        assert_eq!(pkg.bins[1].name, "worker");
        assert_eq!(pkg.examples.len(), 1);
        assert_eq!(pkg.examples[0].name, "hello");
        assert_eq!(pkg.examples[0].path, PathBuf::from("examples/hello.ichor"));

        let bad_toml = r#"
[package]
name = "multi"
version = "0.1.0"

[[bin]]
name = "cli"
path = "src/cli.ichor"
bogus = "nope"
"#;
        let err = Manifest::parse(bad_toml, Path::new("/tmp/multi/ichor.toml")).unwrap_err();
        assert_eq!(err.code, "E0504");
        assert!(err.message.contains("unknown field `bogus`"));
    }

    #[test]
    fn lockfile_v1_backward_compat_and_unsupported_version_diagnostics() {
        let v1_toml = r#"
version = 1
toolchain = "0.1.0"

[[package]]
name = "app"
version = "0.1.0"
is_root = true
source = "."
checksum = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
dependencies = []
granted_unsafe = false
granted_ffi = false
granted_caps = []
granted_test_caps = []
"#;
        let parsed = Lockfile::parse(v1_toml, Path::new("ichor.lock")).expect("parse v1 lockfile");
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.packages.len(), 1);

        let v0_err = Lockfile::parse("version = 0\n", Path::new("ichor.lock")).unwrap_err();
        assert!(v0_err.message.contains("unsupported `ichor.lock` version `0`"));

        let v99_err = Lockfile::parse("version = 99\n", Path::new("ichor.lock")).unwrap_err();
        assert!(v99_err.message.contains("unsupported `ichor.lock` version `99`"));
    }

    #[test]
    fn lockfile_verify_keys_by_name_version_source_without_multi_version_collision() {
        let reg_src = "registry+https://registry.example.test".to_string();
        let mut packages = BTreeMap::new();
        packages.insert(
            "foo@1.0.0".to_string(),
            ResolvedPackage {
                id: "foo@1.0.0".into(),
                name: "foo".into(),
                version: "1.0.0".into(),
                root_dir: PathBuf::from("/tmp/foo-1"),
                manifest_path: PathBuf::from("/tmp/foo-1/ichor.toml"),
                entry_file: PathBuf::from("/tmp/foo-1/src/lib.ichor"),
                lib_target: Some(PathBuf::from("/tmp/foo-1/src/lib.ichor")),
                bin_targets: Vec::new(),
                example_targets: Vec::new(),
                is_root: false,
                is_workspace_member: false,
                source_id: reg_src.clone(),
                checksum: "sha256:1111111111111111111111111111111111111111111111111111111111111111"
                    .into(),
                parent_chain: Vec::new(),
                direct_deps: BTreeMap::new(),
                requested: CapabilitySet::deny_all(),
                granted: CapabilitySet::deny_all(),
            },
        );
        packages.insert(
            "foo@2.0.0".to_string(),
            ResolvedPackage {
                id: "foo@2.0.0".into(),
                name: "foo".into(),
                version: "2.0.0".into(),
                root_dir: PathBuf::from("/tmp/foo-2"),
                manifest_path: PathBuf::from("/tmp/foo-2/ichor.toml"),
                entry_file: PathBuf::from("/tmp/foo-2/src/lib.ichor"),
                lib_target: Some(PathBuf::from("/tmp/foo-2/src/lib.ichor")),
                bin_targets: Vec::new(),
                example_targets: Vec::new(),
                is_root: false,
                is_workspace_member: false,
                source_id: reg_src.clone(),
                checksum: "sha256:2222222222222222222222222222222222222222222222222222222222222222"
                    .into(),
                parent_chain: Vec::new(),
                direct_deps: BTreeMap::new(),
                requested: CapabilitySet::deny_all(),
                granted: CapabilitySet::deny_all(),
            },
        );
        let graph = PackageGraph {
            root_name: "foo@1.0.0".into(),
            root_dir: PathBuf::from("/tmp"),
            root_manifest_path: PathBuf::from("/tmp/ichor.toml"),
            is_workspace: false,
            workspace_members: Vec::new(),
            toolchain_version: Some("0.1.0".into()),
            build_linker: None,
            include_dev: false,
            dev_dependency_names: BTreeSet::new(),
            packages,
        };
        let lock = Lockfile::from_graph(&graph);
        assert_eq!(lock.version, 2);
        assert_eq!(lock.packages.len(), 2);
        lock.verify(&graph, Path::new("ichor.lock"))
            .expect("multi-version registry lockfile must verify cleanly");

        // Tamper only foo@2.0.0's checksum and verify foo@2.0.0 is flagged without colliding with foo@1.0.0
        let mut tampered = lock.clone();
        tampered
            .packages
            .iter_mut()
            .find(|p| p.version == "2.0.0")
            .unwrap()
            .checksum = "sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".into();
        let errs = tampered
            .verify(&graph, Path::new("ichor.lock"))
            .expect_err("tampered foo@2.0.0 must fail verification");
        assert!(errs
            .iter()
            .any(|d| d.message.contains("SHA-256 checksum mismatch") && d.message.contains("foo")));
    }

    #[test]
    fn credentials_file_saved_with_strict_permissions_and_loaded() {
        let tmp = std::env::temp_dir().join(format!(
            "ichor_creds_unit_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let prev_home = std::env::var_os("ICHOR_HOME");
        let prev_tok = std::env::var_os("ICHOR_REGISTRY_TOKEN");
        std::env::set_var("ICHOR_HOME", &tmp);
        std::env::remove_var("ICHOR_REGISTRY_TOKEN");

        let path = registry::save_registry_token("secret-token-xyz", Some("https://reg.example"))
            .expect("save token");
        assert!(path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "credentials.toml must have 0600 permissions");
        }
        assert_eq!(
            registry::load_registry_token("https://reg.example").as_deref(),
            Some("secret-token-xyz")
        );

        // Env var takes precedence over file
        std::env::set_var("ICHOR_REGISTRY_TOKEN", "env-token-override");
        assert_eq!(
            registry::load_registry_token("https://reg.example").as_deref(),
            Some("env-token-override")
        );

        match prev_home {
            Some(v) => std::env::set_var("ICHOR_HOME", v),
            None => std::env::remove_var("ICHOR_HOME"),
        }
        match prev_tok {
            Some(v) => std::env::set_var("ICHOR_REGISTRY_TOKEN", v),
            None => std::env::remove_var("ICHOR_REGISTRY_TOKEN"),
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
