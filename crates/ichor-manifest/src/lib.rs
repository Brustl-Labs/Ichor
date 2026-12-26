pub mod checker;
pub mod toml_parser;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ichor_span::{Diagnostic, Span};

use crate::toml_parser::{parse_toml, TomlValue};

pub use checker::{
    check_item_capabilities, check_manifest_capability_grants, intrinsic_required_capability,
};

/// Canonical manifest filename.
pub const MANIFEST_FILENAME: &str = "ichor.toml";
/// Canonical lockfile filename.
pub const LOCKFILE_FILENAME: &str = "ichor.lock";

/// Host capability categories gated by the default-deny manifest model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HostCapability {
    Fs,
    Net,
    Env,
    Process,
    Clock,
    Io,
    Sys,
}

impl HostCapability {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "fs" => Some(Self::Fs),
            "net" => Some(Self::Net),
            "env" => Some(Self::Env),
            "process" => Some(Self::Process),
            "clock" => Some(Self::Clock),
            "io" => Some(Self::Io),
            "sys" => Some(Self::Sys),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Fs => "fs",
            Self::Net => "net",
            Self::Env => "env",
            Self::Process => "process",
            Self::Clock => "clock",
            Self::Io => "io",
            Self::Sys => "sys",
        }
    }

    pub fn all() -> BTreeSet<Self> {
        [
            Self::Fs,
            Self::Net,
            Self::Env,
            Self::Process,
            Self::Clock,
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
    pub unsafe_span: Option<Span>,
    pub ffi_span: Option<Span>,
    pub cap_spans: BTreeMap<HostCapability, Span>,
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
            unsafe_span: None,
            ffi_span: None,
            cap_spans: BTreeMap::new(),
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
    }

    pub fn is_empty(&self) -> bool {
        !self.allow_unsafe && !self.allow_ffi && self.caps.is_empty()
    }
}

/// Parsed `[package]` section of `ichor.toml`.
#[derive(Debug, Clone)]
pub struct PackageSection {
    pub name: String,
    pub version: String,
    pub edition: Option<String>,
    pub entry: Option<PathBuf>,
    /// Explicit `[package]` `unsafe` / `allow_unsafe` setting, if present.
    pub explicit_unsafe: Option<(bool, Span)>,
    /// Explicit `[package]` `allow_ffi` setting, if present.
    pub explicit_ffi: Option<(bool, Span)>,
    /// Explicit `[package]` `caps = [...]` setting, if present.
    pub explicit_caps: Option<(BTreeSet<HostCapability>, BTreeMap<HostCapability, Span>)>,
}

/// A dependency entry under `[dependencies]` in `ichor.toml`.
#[derive(Debug, Clone)]
pub struct DependencySpec {
    pub name: String,
    pub path: PathBuf,
    pub path_span: Span,
    /// Capabilities granted to this direct dependency in this manifest.
    /// NOTE: Only grants in the ROOT manifest are honored; grants inside non-root manifests
    /// are ignored so transitive dependencies NEVER inherit capabilities.
    pub grants: CapabilitySet,
}

/// Parsed `ichor.toml` manifest.
#[derive(Debug, Clone)]
pub struct Manifest {
    pub manifest_path: PathBuf,
    pub root_dir: PathBuf,
    pub package: PackageSection,
    pub dependencies: BTreeMap<String, DependencySpec>,
    /// `[capabilities.<pkg>]` grants declared in this manifest.
    /// NOTE: Only `[capabilities.<pkg>]` in the ROOT manifest are honored.
    pub capability_grants: BTreeMap<String, CapabilitySet>,
}

fn manifest_err(file: &str, msg: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error("E0504", msg, span).with_file(file)
}

fn parse_cap_array(
    val: &TomlValue,
    file: &str,
) -> Result<(BTreeSet<HostCapability>, BTreeMap<HostCapability, Span>), Diagnostic> {
    let Some(items) = val.as_str_array() else {
        return Err(manifest_err(
            file,
            "`caps` must be an array of capability strings (e.g. `[\"fs\", \"net\"]`)",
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
                    "unknown host capability `{}` (valid capabilities: fs, net, env, process, clock, io, sys)",
                    s
                ),
                sp,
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
    if let Some(val) = table.get("caps") {
        let (set, spans) = parse_cap_array(val, file)?;
        grants.caps = set;
        grants.cap_spans = spans;
    }
    Ok(grants)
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
        })?;
        Self::parse(&source, path)
    }

    /// Parses an `ichor.toml` manifest from source text.
    pub fn parse(source: &str, manifest_path: &Path) -> Result<Self, Diagnostic> {
        let file_str = manifest_path.display().to_string();
        let doc = parse_toml(source, &file_str)?;

        let pkg_tbl = doc.tables.get("package").ok_or_else(|| {
            manifest_err(&file_str, "missing required `[package]` table in `ichor.toml`", Span::dummy())
        })?;

        let name = pkg_tbl
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                manifest_err(
                    &file_str,
                    "missing required string field `name` in `[package]`",
                    Span::dummy(),
                )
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

        let package = PackageSection {
            name,
            version,
            edition,
            entry,
            explicit_unsafe,
            explicit_ffi,
            explicit_caps,
        };

        let mut dependencies: BTreeMap<String, DependencySpec> = BTreeMap::new();

        // Inline dependencies under `[dependencies]`
        if let Some(dep_tbl) = doc.tables.get("dependencies") {
            for (dep_name, dep_val) in dep_tbl {
                match dep_val {
                    TomlValue::Str(p, sp) => {
                        dependencies.insert(
                            dep_name.clone(),
                            DependencySpec {
                                name: dep_name.clone(),
                                path: PathBuf::from(p),
                                path_span: *sp,
                                grants: CapabilitySet::deny_all(),
                            },
                        );
                    }
                    TomlValue::InlineTable(tbl, sp) => {
                        let path_val = tbl.get("path").ok_or_else(|| {
                            manifest_err(
                                &file_str,
                                format!("dependency `{}` must specify a `path`", dep_name),
                                *sp,
                            )
                        })?;
                        let Some(path_str) = path_val.as_str() else {
                            return Err(manifest_err(
                                &file_str,
                                format!("`path` for dependency `{}` must be a string", dep_name),
                                path_val.span(),
                            ));
                        };
                        let grants = parse_capability_fields(tbl, &file_str)?;
                        dependencies.insert(
                            dep_name.clone(),
                            DependencySpec {
                                name: dep_name.clone(),
                                path: PathBuf::from(path_str),
                                path_span: path_val.span(),
                                grants,
                            },
                        );
                    }
                    _ => {
                        return Err(manifest_err(
                            &file_str,
                            format!(
                                "invalid dependency entry for `{}`; expected inline table `{{ path = \"...\" }}`",
                                dep_name
                            ),
                            dep_val.span(),
                        ));
                    }
                }
            }
        }

        // Subtable dependencies `[dependencies.<name>]` and `[capabilities.<name>]`
        let mut capability_grants: BTreeMap<String, CapabilitySet> = BTreeMap::new();
        for (table_name, tbl) in &doc.tables {
            if let Some(dep_name) = table_name.strip_prefix("dependencies.") {
                let path_val = tbl.get("path").ok_or_else(|| {
                    manifest_err(
                        &file_str,
                        format!("`[dependencies.{}]` must specify a `path`", dep_name),
                        Span::dummy(),
                    )
                })?;
                let Some(path_str) = path_val.as_str() else {
                    return Err(manifest_err(
                        &file_str,
                        format!("`path` in `[dependencies.{}]` must be a string", dep_name),
                        path_val.span(),
                    ));
                };
                let grants = parse_capability_fields(tbl, &file_str)?;
                dependencies.insert(
                    dep_name.to_string(),
                    DependencySpec {
                        name: dep_name.to_string(),
                        path: PathBuf::from(path_str),
                        path_span: path_val.span(),
                        grants,
                    },
                );
            } else if let Some(cap_pkg) = table_name.strip_prefix("capabilities.") {
                let grants = parse_capability_fields(tbl, &file_str)?;
                capability_grants
                    .entry(cap_pkg.to_string())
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
            dependencies,
            capability_grants,
        })
    }

    /// Returns the capability set explicitly requested in `[package]` of this manifest.
    pub fn requested_capabilities(&self) -> CapabilitySet {
        let mut req = CapabilitySet::deny_all();
        if let Some((true, sp)) = self.package.explicit_unsafe {
            req.allow_unsafe = true;
            req.unsafe_span = Some(sp);
        }
        if let Some((true, sp)) = self.package.explicit_ffi {
            req.allow_ffi = true;
            req.ffi_span = Some(sp);
        }
        if let Some((caps, spans)) = &self.package.explicit_caps {
            req.caps = caps.clone();
            req.cap_spans = spans.clone();
        }
        req
    }
}

/// A resolved package node in the workspace/dependency graph.
#[derive(Debug, Clone)]
pub struct ResolvedPackage {
    pub name: String,
    pub version: String,
    pub root_dir: PathBuf,
    pub manifest_path: PathBuf,
    pub entry_file: PathBuf,
    pub is_root: bool,
    /// `None` for root or direct dependencies; `Some(parent_name)` for transitive dependencies.
    pub parent_chain: Vec<String>,
    /// Names of direct dependencies of this package.
    pub direct_deps: BTreeMap<String, String>,
    /// Capabilities requested in this package's own `[package]` section.
    pub requested: CapabilitySet,
    /// Effective capabilities granted to this package (default-deny for non-root; granted ONLY by root `ichor.toml`).
    pub granted: CapabilitySet,
}

impl ResolvedPackage {
    pub fn is_transitive(&self) -> bool {
        self.parent_chain.len() > 1
    }

    pub fn dependency_description(&self) -> String {
        if self.is_root {
            format!("root package `{}`", self.name)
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

/// Complete resolved package graph rooted at an application's `ichor.toml`.
#[derive(Debug, Clone)]
pub struct PackageGraph {
    pub root_name: String,
    pub root_dir: PathBuf,
    pub root_manifest_path: PathBuf,
    pub packages: BTreeMap<String, ResolvedPackage>,
}

impl PackageGraph {
    /// Resolves the root `ichor.toml` and all direct and transitive dependencies.
    ///
    /// Security invariant:
    /// - Third-party packages start with `CapabilitySet::deny_all()`.
    /// - Capabilities are granted **exclusively** by the root `ichor.toml` (via `[dependencies]`
    ///   for direct dependencies and/or `[capabilities.<pkg>]` for direct or transitive dependencies).
    /// - Grants declared inside a dependency's own `ichor.toml` are NEVER inherited by its children.
    pub fn resolve(root_manifest_path: &Path) -> Result<Self, Diagnostic> {
        let canonical_root_manifest = std::fs::canonicalize(root_manifest_path)
            .unwrap_or_else(|_| root_manifest_path.to_path_buf());
        let root_manifest = Manifest::from_path(&canonical_root_manifest)?;
        let root_name = root_manifest.package.name.clone();
        let root_dir = root_manifest.root_dir.clone();

        // Compute root package's own effective capabilities:
        // Root defaults to unrestricted unless it explicitly restricts `unsafe`, `allow_ffi`, or `caps`.
        let mut root_granted = CapabilitySet::allow_all();
        if let Some((b, _)) = root_manifest.package.explicit_unsafe {
            root_granted.allow_unsafe = b;
        }
        if let Some((b, _)) = root_manifest.package.explicit_ffi {
            root_granted.allow_ffi = b;
        }
        if let Some((caps, _)) = &root_manifest.package.explicit_caps {
            root_granted.caps = caps.clone();
        }

        // Collect ALL grants declared by the ROOT manifest (both `[dependencies.<pkg>]` and `[capabilities.<pkg>]`).
        let mut root_dep_grants: BTreeMap<String, CapabilitySet> = BTreeMap::new();
        for (dep_name, spec) in &root_manifest.dependencies {
            root_dep_grants
                .entry(dep_name.clone())
                .or_default()
                .union_with(&spec.grants);
        }
        for (pkg_name, grants) in &root_manifest.capability_grants {
            root_dep_grants
                .entry(pkg_name.clone())
                .or_default()
                .union_with(grants);
        }

        let mut packages: BTreeMap<String, ResolvedPackage> = BTreeMap::new();
        let mut active: BTreeSet<PathBuf> = BTreeSet::new();

        fn default_entry_file(manifest: &Manifest, is_root: bool) -> PathBuf {
            if let Some(entry) = &manifest.package.entry {
                return manifest.root_dir.join(entry);
            }
            let candidates: &[&str] = if is_root {
                &["src/main.ichor", "main.ichor", "src/lib.ichor", "lib.ichor"]
            } else {
                &["src/lib.ichor", "lib.ichor", "src/main.ichor", "main.ichor"]
            };
            for c in candidates {
                let p = manifest.root_dir.join(c);
                if p.is_file() {
                    return p;
                }
            }
            manifest.root_dir.join(if is_root {
                "src/main.ichor"
            } else {
                "src/lib.ichor"
            })
        }

        fn visit_pkg(
            manifest: Manifest,
            is_root: bool,
            parent_chain: Vec<String>,
            root_granted: &CapabilitySet,
            root_dep_grants: &BTreeMap<String, CapabilitySet>,
            packages: &mut BTreeMap<String, ResolvedPackage>,
            active: &mut BTreeSet<PathBuf>,
        ) -> Result<String, Diagnostic> {
            let canonical_dir = std::fs::canonicalize(&manifest.root_dir)
                .unwrap_or_else(|_| manifest.root_dir.clone());
            if active.contains(&canonical_dir) {
                return Err(manifest_err(
                    &manifest.manifest_path.display().to_string(),
                    format!(
                        "circular package dependency detected involving `{}`",
                        manifest.package.name
                    ),
                    Span::dummy(),
                ));
            }
            active.insert(canonical_dir.clone());

            let pkg_name = manifest.package.name.clone();
            let mut direct_deps = BTreeMap::new();

            for (dep_alias, dep_spec) in &manifest.dependencies {
                let dep_dir = manifest.root_dir.join(&dep_spec.path);
                let dep_manifest_path = dep_dir.join(MANIFEST_FILENAME);
                if !dep_manifest_path.is_file() {
                    return Err(manifest_err(
                        &manifest.manifest_path.display().to_string(),
                        format!(
                            "dependency `{}` of `{}` has no `{}` at `{}`",
                            dep_alias,
                            pkg_name,
                            MANIFEST_FILENAME,
                            dep_manifest_path.display()
                        ),
                        dep_spec.path_span,
                    ));
                }
                let dep_manifest = Manifest::from_path(&dep_manifest_path)?;
                let mut child_chain = parent_chain.clone();
                child_chain.push(pkg_name.clone());
                let resolved_child_name = visit_pkg(
                    dep_manifest,
                    false,
                    child_chain,
                    root_granted,
                    root_dep_grants,
                    packages,
                    active,
                )?;
                direct_deps.insert(dep_alias.clone(), resolved_child_name);
            }

            let granted = if is_root {
                root_granted.clone()
            } else {
                // Default-deny: ONLY grants from the ROOT manifest apply.
                // Grants in intermediate parent manifests are NEVER inherited.
                root_dep_grants
                    .get(&pkg_name)
                    .cloned()
                    .unwrap_or_else(CapabilitySet::deny_all)
            };

            let raw_entry = default_entry_file(&manifest, is_root);
            let entry_file = std::fs::canonicalize(&raw_entry).unwrap_or(raw_entry);
            let requested = manifest.requested_capabilities();

            packages
                .entry(pkg_name.clone())
                .or_insert_with(|| ResolvedPackage {
                    name: pkg_name.clone(),
                    version: manifest.package.version.clone(),
                    root_dir: canonical_dir.clone(),
                    manifest_path: manifest.manifest_path.clone(),
                    entry_file,
                    is_root,
                    parent_chain,
                    direct_deps,
                    requested,
                    granted,
                });

            active.remove(&canonical_dir);
            Ok(pkg_name)
        }

        visit_pkg(
            root_manifest,
            true,
            Vec::new(),
            &root_granted,
            &root_dep_grants,
            &mut packages,
            &mut active,
        )?;

        Ok(PackageGraph {
            root_name,
            root_dir,
            root_manifest_path: canonical_root_manifest,
            packages,
        })
    }

    pub fn root_package(&self) -> &ResolvedPackage {
        &self.packages[&self.root_name]
    }

    /// Finds which resolved package owns `file_path` (by longest canonical directory prefix match).
    pub fn owner_of_file(&self, file_path: &Path) -> Option<&ResolvedPackage> {
        let canonical = std::fs::canonicalize(file_path).unwrap_or_else(|_| file_path.to_path_buf());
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
                return Some(in_src);
            }
            let in_root = dep_pkg.root_dir.join(&rel);
            if in_root.is_file() {
                return Some(in_root);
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

/// Entry in `ichor.lock` pinning a resolved package and its approved capabilities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockPackage {
    pub name: String,
    pub version: String,
    pub is_root: bool,
    pub source: String,
    pub checksum: String,
    pub granted_unsafe: bool,
    pub granted_ffi: bool,
    pub granted_caps: Vec<String>,
}

/// Deterministic lockfile (`ichor.lock`) recording resolved packages and approved capability grants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lockfile {
    pub version: u32,
    pub packages: Vec<LockPackage>,
}

fn fnv1a_hash_package(pkg: &ResolvedPackage) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    };
    if let Ok(manifest_bytes) = std::fs::read(&pkg.manifest_path) {
        feed(&manifest_bytes);
    }
    if let Ok(entry_bytes) = std::fs::read(&pkg.entry_file) {
        feed(&entry_bytes);
    }
    format!("{:016x}", h)
}

impl Lockfile {
    pub fn from_graph(graph: &PackageGraph) -> Self {
        let mut packages = Vec::new();
        for pkg in graph.packages.values() {
            let source = pkg
                .root_dir
                .strip_prefix(&graph.root_dir)
                .map(|p| {
                    let s = p.display().to_string();
                    if s.is_empty() { ".".to_string() } else { s }
                })
                .unwrap_or_else(|_| pkg.root_dir.display().to_string());
            packages.push(LockPackage {
                name: pkg.name.clone(),
                version: pkg.version.clone(),
                is_root: pkg.is_root,
                source,
                checksum: fnv1a_hash_package(pkg),
                granted_unsafe: pkg.granted.allow_unsafe,
                granted_ffi: pkg.granted.allow_ffi,
                granted_caps: pkg
                    .granted
                    .caps
                    .iter()
                    .map(|c| c.as_str().to_string())
                    .collect(),
            });
        }
        Lockfile {
            version: 1,
            packages,
        }
    }

    pub fn to_toml_string(&self) -> String {
        let mut out = String::from(
            "# Auto-generated by Ichor — records resolved packages and approved capability grants.\n",
        );
        for pkg in &self.packages {
            out.push_str("\n[[package]]\n");
            out.push_str(&format!("name = \"{}\"\n", pkg.name));
            out.push_str(&format!("version = \"{}\"\n", pkg.version));
            out.push_str(&format!("is_root = {}\n", pkg.is_root));
            out.push_str(&format!("source = \"{}\"\n", pkg.source));
            out.push_str(&format!("checksum = \"{}\"\n", pkg.checksum));
            out.push_str(&format!("granted_unsafe = {}\n", pkg.granted_unsafe));
            out.push_str(&format!("granted_ffi = {}\n", pkg.granted_ffi));
            let caps_list: Vec<String> = pkg
                .granted_caps
                .iter()
                .map(|c| format!("\"{}\"", c))
                .collect();
            out.push_str(&format!("granted_caps = [{}]\n", caps_list.join(", ")));
        }
        out
    }

    pub fn parse(source: &str, path: &Path) -> Result<Self, Diagnostic> {
        let file_str = path.display().to_string();
        let doc = parse_toml(source, &file_str)?;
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
                packages.push(LockPackage {
                    name,
                    version,
                    is_root,
                    source,
                    checksum,
                    granted_unsafe,
                    granted_ffi,
                    granted_caps,
                });
            }
        }
        Ok(Lockfile {
            version: 1,
            packages,
        })
    }
}

/// Formats a human-readable capability audit report for `ichor audit`.
pub fn format_audit_report(graph: &PackageGraph) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Ichor Capability Audit — root package `{}` ({})\n",
        graph.root_name,
        graph.root_manifest_path.display()
    ));
    out.push_str("============================================================\n");
    for pkg in graph.packages.values() {
        let role = if pkg.is_root {
            "root".to_string()
        } else if pkg.is_transitive() {
            format!("transitive via {}", pkg.parent_chain[1..].join(" -> "))
        } else {
            "direct".to_string()
        };
        let caps_str: Vec<&str> = pkg.granted.caps.iter().map(|c| c.as_str()).collect();
        out.push_str(&format!(
            "  {} v{} [{}]\n    granted: unsafe={}, allow_ffi={}, caps=[{}]\n",
            pkg.name,
            pkg.version,
            role,
            pkg.granted.allow_unsafe,
            pkg.granted.allow_ffi,
            caps_str.join(", ")
        ));
        if !pkg.is_root && !pkg.requested.is_empty() {
            let req_caps: Vec<&str> = pkg.requested.caps.iter().map(|c| c.as_str()).collect();
            out.push_str(&format!(
                "    requested: unsafe={}, allow_ffi={}, caps=[{}]\n",
                pkg.requested.allow_unsafe,
                pkg.requested.allow_ffi,
                req_caps.join(", ")
            ));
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
        assert_eq!(m.package.name, "demo_app");
        assert_eq!(m.package.version, "0.2.0");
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
    fn lockfile_roundtrips_cleanly() {
        let lock = Lockfile {
            version: 1,
            packages: vec![LockPackage {
                name: "app".into(),
                version: "0.1.0".into(),
                is_root: true,
                source: ".".into(),
                checksum: "0123456789abcdef".into(),
                granted_unsafe: true,
                granted_ffi: true,
                granted_caps: vec!["fs".into(), "net".into()],
            }],
        };
        let rendered = lock.to_toml_string();
        let parsed = Lockfile::parse(&rendered, Path::new("ichor.lock")).expect("parse lockfile");
        assert_eq!(parsed, lock);
    }
}
