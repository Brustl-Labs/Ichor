use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use ichor_span::{Diagnostic, Span};

use crate::registry::{
    fetch_git_dependency, fetch_registry_dependency, publish_to_registry, save_registry_token,
};
use crate::semver::parse_pkg_spec;
use crate::sha256::sha256_directory;
use crate::toolchain::active_toolchain_version;
use crate::{
    format_audit_report, manifest_err, HostCapability, Lockfile, Manifest, PackageGraph,
    ResolveOptions, LOCKFILE_FILENAME, MANIFEST_FILENAME,
};

/// Options for `ichor pkg add`.
#[derive(Debug, Clone, Default)]
pub struct AddOptions {
    pub spec: String,
    pub path: Option<PathBuf>,
    pub git: Option<String>,
    pub rev: Option<String>,
    pub tag: Option<String>,
    pub branch: Option<String>,
    pub registry: Option<String>,
    pub dev: bool,
    pub grants: Vec<String>,
    pub offline: bool,
    pub locked: bool,
}

/// Options for `ichor pkg publish`.
#[derive(Debug, Clone, Default)]
pub struct PublishOptions {
    pub registry: Option<String>,
    pub dry_run: bool,
    pub out_dir: Option<PathBuf>,
}

/// Initializes a new single package or multi-package workspace with `ichor.toml`.
pub fn pkg_init(
    dir: &Path,
    workspace: bool,
    name: Option<&str>,
    is_lib: bool,
) -> Result<String, Diagnostic> {
    let manifest_path = dir.join(MANIFEST_FILENAME);
    let file_str = manifest_path.display().to_string();
    if manifest_path.exists() {
        return Err(manifest_err(
            &file_str,
            format!("`{}` already exists", manifest_path.display()),
            Span::dummy(),
        )
        .with_note(
            "choose a different directory or edit the existing `ichor.toml` directly",
            None,
        ));
    }

    std::fs::create_dir_all(dir).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to create directory `{}`: {}", dir.display(), e),
            Span::dummy(),
        )
    })?;

    let tc_ver = active_toolchain_version();
    if workspace {
        let content = format!(
            "[workspace]\nmembers = [\n    \"pkg/**\",\n    \"apps/*\",\n]\nexclude = []\n\n[toolchain]\nversion = \"{}\"\n\n[grants]\n",
            tc_ver
        );
        std::fs::write(&manifest_path, content).map_err(|e| {
            manifest_err(
                &file_str,
                format!("failed to write `{}`: {}", manifest_path.display(), e),
                Span::dummy(),
            )
        })?;
        return Ok(format!(
            "Initialized Ichor workspace at `{}`\n  Add member packages with `ichor pkg init pkg/<name> --lib` or `ichor pkg init apps/<name>`\n",
            manifest_path.display()
        ));
    }

    let pkg_name = name
        .map(str::to_string)
        .or_else(|| {
            std::fs::canonicalize(dir)
                .ok()
                .and_then(|c| c.file_name().and_then(|n| n.to_str()).map(str::to_string))
                .or_else(|| dir.file_name().and_then(|n| n.to_str()).map(str::to_string))
        })
        .unwrap_or_else(|| "ichor_pkg".to_string());

    let entry = if is_lib {
        "src/lib.ichor"
    } else {
        "src/main.ichor"
    };
    let manifest_content = format!(
        "[package]\nname = \"{}\"\nversion = \"0.1.0\"\nedition = \"2026\"\nentry = \"{}\"\n\n[capabilities]\nruntime = []\ntest = []\n\n[dependencies]\n\n[dev-dependencies]\n\n[grants]\n\n[toolchain]\nversion = \"{}\"\n",
        pkg_name, entry, tc_ver
    );
    std::fs::write(&manifest_path, manifest_content).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to write `{}`: {}", manifest_path.display(), e),
            Span::dummy(),
        )
    })?;

    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to create `{}`: {}", src_dir.display(), e),
            Span::dummy(),
        )
    })?;

    let entry_path = dir.join(entry);
    if !entry_path.exists() {
        let starter = if is_lib {
            "fn version_code() -> i64 {\n    return 1;\n}\n"
        } else {
            "fn main() -> i64 {\n    print_i64(0);\n    return 0;\n}\n"
        };
        std::fs::write(&entry_path, starter).map_err(|e| {
            manifest_err(
                &file_str,
                format!("failed to write `{}`: {}", entry_path.display(), e),
                Span::dummy(),
            )
        })?;
    }

    Ok(format!(
        "Initialized Ichor package `{}` at `{}`\n",
        pkg_name,
        manifest_path.display()
    ))
}

/// Adds a dependency (path, git, or sparse registry) to `ichor.toml`, resolves & fetches it,
/// updates `ichor.lock` with SHA-256 digests, and reports requested capabilities.
pub fn pkg_add(manifest_path: &Path, opts: &AddOptions) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    if opts.locked {
        return Err(manifest_err(
            &file_str,
            "cannot run `ichor pkg add` with `--locked` because adding a dependency mutates `ichor.toml` and `ichor.lock`",
            Span::dummy(),
        )
        .with_note("remove `--locked` to add the dependency and update `ichor.lock`", None));
    }

    let manifest = Manifest::from_path(manifest_path)?;
    let (dep_name, version_req) = parse_pkg_spec(&opts.spec).map_err(|e| {
        manifest_err(&file_str, e, Span::dummy())
            .with_note("example: `ichor pkg add http-client@^1.2` or `ichor pkg add mylib --path deps/mylib`", None)
    })?;

    // Validate any `--grant` capability names up front
    let mut validated_grants: Vec<HostCapability> = Vec::new();
    for g in &opts.grants {
        for tok in g.split(',') {
            let trimmed = tok.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cap = HostCapability::parse(trimmed).ok_or_else(|| {
                manifest_err(
                    &file_str,
                    format!(
                        "unknown capability `{}` passed to `--grant` for package `{}`",
                        trimmed, dep_name
                    ),
                    Span::dummy(),
                )
                .with_note(
                    "valid capabilities: .Fs, .Net, .Process, .Env, .Stdio, .Tty, .Clock, .Random, .Db, .Scheduler",
                    None,
                )
            })?;
            validated_grants.push(cap);
        }
    }

    // Build TOML entry and pre-validate source resolution
    let (dep_line, resolved_info) = if let Some(p) = &opts.path {
        let target_dir = manifest.root_dir.join(p);
        let dep_manifest_path = target_dir.join(MANIFEST_FILENAME);
        if !dep_manifest_path.is_file() {
            return Err(manifest_err(
                &file_str,
                format!(
                    "local dependency `{}` has no `{}` at `{}`",
                    dep_name,
                    MANIFEST_FILENAME,
                    dep_manifest_path.display()
                ),
                Span::dummy(),
            )
            .with_note(
                format!(
                    "check `--path` or run `ichor pkg init {} --lib` first",
                    p.display()
                ),
                None,
            ));
        }
        let dep_m = Manifest::from_path(&dep_manifest_path)?;
        let sha = sha256_directory(&target_dir).unwrap_or_default();
        let entry = format!("{} = {{ path = \"{}\" }}", dep_name, p.display());
        (
            entry,
            format!(
                "path `{}` (v{}, {})",
                p.display(),
                dep_m.package.as_ref().map(|p| p.version.as_str()).unwrap_or("0.1.0"),
                sha
            ),
        )
    } else if let Some(git_url) = &opts.git {
        let fetched = fetch_git_dependency(
            &dep_name,
            git_url,
            opts.rev.as_deref(),
            opts.tag.as_deref(),
            opts.branch.as_deref(),
            opts.offline,
            &file_str,
            Span::dummy(),
        )?;
        let mut fields = vec![format!("git = \"{}\"", git_url)];
        if let Some(rev) = &opts.rev {
            fields.push(format!("rev = \"{}\"", rev));
        } else if let Some(tag) = &opts.tag {
            fields.push(format!("tag = \"{}\"", tag));
        } else if let Some(branch) = &opts.branch {
            fields.push(format!("branch = \"{}\"", branch));
        } else {
            fields.push(format!("rev = \"{}\"", fetched.resolved_rev));
        }
        let entry = format!("{} = {{ {} }}", dep_name, fields.join(", "));
        (
            entry,
            format!("git `{}` @ {}", git_url, &fetched.resolved_rev[..fetched.resolved_rev.len().min(12)]),
        )
    } else {
        let ver_constraint = version_req.clone().unwrap_or_else(|| "*".to_string());
        let reg_url = opts
            .registry
            .clone()
            .or_else(|| manifest.resolve_registry_url(None))
            .ok_or_else(|| {
                manifest_err(
                    &file_str,
                    format!(
                        "no registry configured to resolve `{}` ({})",
                        dep_name, ver_constraint
                    ),
                    Span::dummy(),
                )
                .with_note(
                    "pass `--registry <url>`, set `ICHOR_REGISTRY`, or add `[registries]\ndefault = \"<url>\"` in `ichor.toml`",
                    None,
                )
            })?;
        let fetched = fetch_registry_dependency(
            &dep_name,
            &ver_constraint,
            &reg_url,
            None,
            None,
            opts.offline,
            &file_str,
            Span::dummy(),
        )?;
        let entry = if let Some(reg_opt) = &opts.registry {
            format!(
                "{} = {{ version = \"{}\", registry = \"{}\" }}",
                dep_name, ver_constraint, reg_opt
            )
        } else {
            format!("{} = \"{}\"", dep_name, ver_constraint)
        };
        (
            entry,
            format!(
                "registry `{}` (v{}, {})",
                reg_url, fetched.version, fetched.archive_sha256
            ),
        )
    };

    // Update `ichor.toml`
    let section = if opts.dev {
        "dev-dependencies"
    } else {
        "dependencies"
    };
    let original_source = std::fs::read_to_string(manifest_path).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to read `{}`: {}", manifest_path.display(), e),
            Span::dummy(),
        )
    })?;
    let mut source = upsert_table_entry(&original_source, section, &dep_name, &dep_line);

    if !validated_grants.is_empty() {
        let caps_formatted: Vec<String> = validated_grants
            .iter()
            .map(|c| format!("\"{}\"", c.display_name()))
            .collect();
        let grant_line = format!("{} = [{}]", dep_name, caps_formatted.join(", "));
        source = upsert_table_entry(&source, "grants", &dep_name, &grant_line);
    }

    let mut rollback = ManifestRollbackGuard::new(manifest_path, original_source.into_bytes());
    std::fs::write(manifest_path, &source).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to write `{}`: {}", manifest_path.display(), e),
            Span::dummy(),
        )
    })?;

    // Re-resolve full graph and write `ichor.lock`
    let graph = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline: opts.offline,
            locked: false,
            include_dev: true,
            ..Default::default()
        },
    )?;
    let lock = Lockfile::from_graph(&graph);
    let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
    std::fs::write(&lock_path, lock.to_toml_string()).map_err(|e| {
        manifest_err(
            &lock_path.display().to_string(),
            format!("failed to write `{}`: {}", lock_path.display(), e),
            Span::dummy(),
        )
    })?;
    rollback.commit();

    let mut out = format!(
        "Added `{}` from {} to `[{}]` in `{}`\nUpdated `{}`\n",
        dep_name,
        resolved_info,
        section,
        manifest_path.display(),
        lock_path.display()
    );

    if let Some(pkg) = graph.get_package(&dep_name) {
        if !pkg.requested.caps.is_empty()
            || !pkg.requested.test_caps.is_empty()
            || pkg.requested.allow_unsafe
            || pkg.requested.allow_ffi
        {
            let req_caps: Vec<&str> = pkg
                .requested
                .caps
                .iter()
                .map(|c| c.display_name())
                .collect();
            let missing: Vec<&str> = pkg
                .requested
                .caps
                .iter()
                .filter(|c| !pkg.granted.caps.contains(c))
                .map(|c| c.display_name())
                .collect();
            out.push_str(&format!(
                "  Requested capabilities for `{}`: caps=[{}], unsafe={}, allow_ffi={}\n",
                dep_name,
                req_caps.join(", "),
                pkg.requested.allow_unsafe,
                pkg.requested.allow_ffi
            ));
            if !missing.is_empty() {
                let quoted: Vec<String> = missing.iter().map(|c| format!("\"{}\"", c)).collect();
                out.push_str(&format!(
                    "  Note: ungranted capabilities [{}]. To grant them, add under `[grants]` in `ichor.toml`:\n    {} = [{}]\n",
                    missing.join(", "),
                    dep_name,
                    quoted.join(", ")
                ));
            }
        }
    }

    Ok(out)
}

/// Removes a dependency from `ichor.toml` and updates `ichor.lock`.
pub fn pkg_remove(manifest_path: &Path, dep_name: &str, dev: bool) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    let manifest = Manifest::from_path(manifest_path)?;
    let section = if dev {
        "dev-dependencies"
    } else {
        "dependencies"
    };
    let exists = if dev {
        manifest.dev_dependencies.contains_key(dep_name)
    } else {
        manifest.dependencies.contains_key(dep_name)
    };
    if !exists {
        return Err(manifest_err(
            &file_str,
            format!(
                "dependency `{}` not found in `[{}]` of `{}`",
                dep_name,
                section,
                manifest_path.display()
            ),
            Span::dummy(),
        )
        .with_note(
            format!(
                "check `[dependencies]` / `[dev-dependencies]` in `{}` or pass `--dev` for dev-dependencies",
                manifest_path.display()
            ),
            None,
        ));
    }

    let original_source = std::fs::read_to_string(manifest_path).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to read `{}`: {}", manifest_path.display(), e),
            Span::dummy(),
        )
    })?;
    let updated = remove_table_entry(&original_source, section, dep_name);
    let mut rollback = ManifestRollbackGuard::new(manifest_path, original_source.into_bytes());
    std::fs::write(manifest_path, &updated).map_err(|e| {
        manifest_err(
            &file_str,
            format!("failed to write `{}`: {}", manifest_path.display(), e),
            Span::dummy(),
        )
    })?;

    let graph = PackageGraph::resolve(manifest_path)?;
    let lock = Lockfile::from_graph(&graph);
    let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
    std::fs::write(&lock_path, lock.to_toml_string()).map_err(|e| {
        manifest_err(
            &lock_path.display().to_string(),
            format!("failed to write `{}`: {}", lock_path.display(), e),
            Span::dummy(),
        )
    })?;
    rollback.commit();

    Ok(format!(
        "Removed `{}` from `[{}]` and updated `{}`\n",
        dep_name,
        section,
        lock_path.display()
    ))
}

/// Re-resolves dependencies (ignoring previous pins for all packages or only `target_pkg`
/// and its exclusively-owned transitive dependencies) and writes an updated `ichor.lock`.
pub fn pkg_update(
    manifest_path: &Path,
    target_pkg: Option<&str>,
    offline: bool,
) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    let manifest = Manifest::from_path(manifest_path)?;
    let lock_path = manifest.root_dir.join(LOCKFILE_FILENAME);

    // Temporarily move aside existing lockfile if updating all, so latest compatible versions are selected.
    // When `target_pkg` is specified, keep `ichor.lock` and unlock ONLY `target_pkg` and its
    // transitive dependencies that are not pinned via another branch of the graph.
    let mut unlocked_packages: BTreeSet<String> = BTreeSet::new();
    let backup = if target_pkg.is_none() && lock_path.is_file() {
        let content = std::fs::read_to_string(&lock_path).ok();
        let _ = std::fs::remove_file(&lock_path);
        content
    } else {
        if let Some(target) = target_pkg {
            unlocked_packages.insert(target.to_string());
            if lock_path.is_file() {
                if let Ok(lock_src) = std::fs::read_to_string(&lock_path) {
                    if let Ok(existing_lock) = Lockfile::parse(&lock_src, &lock_path) {
                        // Compute packages reachable from root/local packages WITHOUT traversing `target`.
                        let mut keep_pinned: BTreeSet<String> = BTreeSet::new();
                        let mut queue: Vec<String> = existing_lock
                            .packages
                            .iter()
                            .filter(|p| {
                                (p.is_root || p.source == "." || p.source.starts_with("path+"))
                                    && p.name != target
                            })
                            .map(|p| p.name.clone())
                            .collect();
                        while let Some(cur) = queue.pop() {
                            if !keep_pinned.insert(cur.clone()) {
                                continue;
                            }
                            for lp in &existing_lock.packages {
                                if lp.name == cur {
                                    for dep in &lp.dependencies {
                                        if dep != target && !keep_pinned.contains(dep) {
                                            queue.push(dep.clone());
                                        }
                                    }
                                }
                            }
                        }

                        // Compute packages reachable FROM `target`.
                        let mut under_target: BTreeSet<String> = BTreeSet::new();
                        let mut tqueue: Vec<String> = vec![target.to_string()];
                        while let Some(cur) = tqueue.pop() {
                            if !under_target.insert(cur.clone()) {
                                continue;
                            }
                            for lp in &existing_lock.packages {
                                if lp.name == cur {
                                    for dep in &lp.dependencies {
                                        if !under_target.contains(dep) {
                                            tqueue.push(dep.clone());
                                        }
                                    }
                                }
                            }
                        }

                        for pkg_name in under_target {
                            if !keep_pinned.contains(&pkg_name) {
                                unlocked_packages.insert(pkg_name);
                            }
                        }
                    }
                }
            }
        }
        None
    };

    let graph_res = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline,
            locked: false,
            include_dev: true,
            unlocked_packages,
        },
    );

    let graph = match graph_res {
        Ok(g) => g,
        Err(e) => {
            if let Some(old) = backup {
                let _ = std::fs::write(&lock_path, old);
            }
            return Err(e);
        }
    };

    if let Some(name) = target_pkg {
        if graph.get_package(name).is_none() {
            return Err(manifest_err(
                &file_str,
                format!("package `{}` is not in the dependency graph", name),
                Span::dummy(),
            )
            .with_note("run `ichor pkg audit` to list all resolved packages", None));
        }
    }

    let lock = Lockfile::from_graph(&graph);
    std::fs::write(&lock_path, lock.to_toml_string()).map_err(|e| {
        manifest_err(
            &lock_path.display().to_string(),
            format!("failed to write `{}`: {}", lock_path.display(), e),
            Span::dummy(),
        )
    })?;

    Ok(format!(
        "Updated `{}` ({} package(s) resolved)\n",
        lock_path.display(),
        lock.packages.len()
    ))
}

/// Generates or validates `ichor.lock`. With `--locked`, refuses mutations and verifies lockfile matches.
pub fn pkg_lock(
    manifest_path: &Path,
    locked: bool,
    offline: bool,
) -> Result<String, Vec<Diagnostic>> {
    let graph = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline,
            locked,
            include_dev: true,
            ..Default::default()
        },
    )
    .map_err(|d| vec![d])?;

    let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
    if locked {
        if !lock_path.is_file() {
            return Err(vec![manifest_err(
                &lock_path.display().to_string(),
                format!(
                    "`--locked` requires `{}` to exist, but it was not found",
                    lock_path.display()
                ),
                Span::dummy(),
            )
            .with_note("run `ichor pkg lock` to generate `ichor.lock` first", None)]);
        }
        let lock_src = std::fs::read_to_string(&lock_path).map_err(|e| {
            vec![manifest_err(
                &lock_path.display().to_string(),
                format!("failed to read `{}`: {}", lock_path.display(), e),
                Span::dummy(),
            )]
        })?;
        let existing = Lockfile::parse(&lock_src, &lock_path).map_err(|d| vec![d])?;
        existing.verify(&graph, &lock_path)?;
        return Ok(format!(
            "Verified `{}` ({} package(s) match SHA-256 checksums and grants)\n",
            lock_path.display(),
            existing.packages.len()
        ));
    }

    let lock = Lockfile::from_graph(&graph);
    std::fs::write(&lock_path, lock.to_toml_string()).map_err(|e| {
        vec![manifest_err(
            &lock_path.display().to_string(),
            format!("failed to write `{}`: {}", lock_path.display(), e),
            Span::dummy(),
        )]
    })?;
    Ok(format!(
        "Wrote `{}` ({} package(s) locked with SHA-256 digests)\n",
        lock_path.display(),
        lock.packages.len()
    ))
}

/// Fetches all dependencies into cache. With `--locked`, strictly verifies every cached artifact
/// checksum and manifest dependency against `ichor.lock` without mutating it.
pub fn pkg_fetch(
    manifest_path: &Path,
    locked: bool,
    offline: bool,
) -> Result<String, Vec<Diagnostic>> {
    let graph = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline,
            locked,
            include_dev: true,
            ..Default::default()
        },
    )
    .map_err(|d| vec![d])?;

    let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
    if locked {
        if !lock_path.is_file() {
            return Err(vec![manifest_err(
                &lock_path.display().to_string(),
                format!(
                    "`ichor pkg fetch --locked` requires `{}` to exist",
                    lock_path.display()
                ),
                Span::dummy(),
            )
            .with_note("run `ichor pkg lock` to generate `ichor.lock` first", None)]);
        }
        let lock_src = std::fs::read_to_string(&lock_path).map_err(|e| {
            vec![manifest_err(
                &lock_path.display().to_string(),
                format!("failed to read `{}`: {}", lock_path.display(), e),
                Span::dummy(),
            )]
        })?;
        let existing = Lockfile::parse(&lock_src, &lock_path).map_err(|d| vec![d])?;
        existing.verify(&graph, &lock_path)?;
        return Ok(format!(
            "Fetched and verified {} package(s) against `{}` (all SHA-256 checksums OK)\n",
            graph.packages.len(),
            lock_path.display()
        ));
    }

    if !lock_path.is_file() {
        let lock = Lockfile::from_graph(&graph);
        let _ = std::fs::write(&lock_path, lock.to_toml_string());
    }
    Ok(format!(
        "Fetched {} package(s) for `{}`\n",
        graph.packages.len(),
        graph.root_name
    ))
}

/// Prints dependency provenance chains and granted capabilities for `target_pkg`.
pub fn pkg_why(manifest_path: &Path, target_pkg: &str) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    let graph = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline: false,
            locked: false,
            include_dev: true,
            ..Default::default()
        },
    )?;

    let Some(pkg) = graph.get_package(target_pkg) else {
        let known: Vec<&str> = graph.packages.values().map(|p| p.name.as_str()).collect();
        return Err(manifest_err(
            &file_str,
            format!(
                "package `{}` is not in the dependency graph of `{}`",
                target_pkg, graph.root_name
            ),
            Span::dummy(),
        )
        .with_note(
            format!("resolved packages are: [{}]", known.join(", ")),
            None,
        ));
    };

    // Build reverse dependency paths from roots/workspace members to target_pkg
    let mut paths: Vec<Vec<String>> = Vec::new();
    let roots: Vec<String> = if graph.is_workspace {
        graph.workspace_members.clone()
    } else {
        graph
            .root_package()
            .map(|p| vec![p.id.clone()])
            .unwrap_or_default()
    };

    fn dfs_paths(
        current_id: &str,
        target_id: &str,
        graph: &PackageGraph,
        stack: &mut Vec<String>,
        visited: &mut BTreeSet<String>,
        out: &mut Vec<Vec<String>>,
    ) {
        let display_name = graph
            .packages
            .get(current_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| current_id.to_string());
        stack.push(display_name);
        if current_id == target_id {
            out.push(stack.clone());
            stack.pop();
            return;
        }
        if let Some(node) = graph.packages.get(current_id) {
            for dep_id in node.direct_deps.values() {
                if !visited.contains(dep_id) {
                    visited.insert(dep_id.clone());
                    dfs_paths(dep_id, target_id, graph, stack, visited, out);
                    visited.remove(dep_id);
                }
            }
        }
        stack.pop();
    }

    for r in &roots {
        let mut stack = Vec::new();
        let mut visited = BTreeSet::new();
        visited.insert(r.clone());
        dfs_paths(r, &pkg.id, &graph, &mut stack, &mut visited, &mut paths);
    }

    let mut out = format!(
        "Package `{}` v{} ({})\n",
        pkg.name, pkg.version, pkg.source_id
    );
    out.push_str(&format!("  checksum: {}\n", pkg.checksum));
    let granted_caps: Vec<&str> = pkg.granted.caps.iter().map(|c| c.display_name()).collect();
    out.push_str(&format!(
        "  granted capabilities: unsafe={}, allow_ffi={}, caps=[{}]\n",
        pkg.granted.allow_unsafe,
        pkg.granted.allow_ffi,
        granted_caps.join(", ")
    ));
    if !pkg.requested.is_empty() {
        let req_caps: Vec<&str> = pkg
            .requested
            .caps
            .iter()
            .map(|c| c.display_name())
            .collect();
        out.push_str(&format!(
            "  requested capabilities: unsafe={}, allow_ffi={}, caps=[{}]\n",
            pkg.requested.allow_unsafe,
            pkg.requested.allow_ffi,
            req_caps.join(", ")
        ));
    }
    out.push_str("  dependency chains:\n");
    if paths.is_empty() {
        out.push_str(&format!("    {}\n", pkg.name));
    } else {
        for chain in paths {
            out.push_str(&format!("    {}\n", chain.join(" -> ")));
        }
    }
    Ok(out)
}

/// Prints detailed metadata for `target_pkg`.
pub fn pkg_info(manifest_path: &Path, target_pkg: Option<&str>) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    let graph = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline: false,
            locked: false,
            include_dev: true,
            ..Default::default()
        },
    )?;

    let name = target_pkg.unwrap_or(&graph.root_name);
    let pkg_opt = match target_pkg {
        Some(n) => graph.get_package(n),
        None => graph.root_package(),
    };
    let Some(pkg) = pkg_opt else {
        let known: Vec<&str> = graph.packages.values().map(|p| p.name.as_str()).collect();
        return Err(manifest_err(
            &file_str,
            format!("package `{}` not found in resolved graph", name),
            Span::dummy(),
        )
        .with_note(
            format!("available packages: [{}]", known.join(", ")),
            None,
        ));
    };

    let deps: Vec<String> = pkg
        .direct_deps
        .iter()
        .map(|(alias, resolved_id)| {
            let resolved_name = graph
                .packages
                .get(resolved_id)
                .map(|p| p.name.as_str())
                .unwrap_or(resolved_id.as_str());
            if alias == resolved_name {
                resolved_name.to_string()
            } else {
                format!("{} ({})", alias, resolved_name)
            }
        })
        .collect();
    let granted_caps: Vec<&str> = pkg.granted.caps.iter().map(|c| c.display_name()).collect();
    let granted_tcaps: Vec<&str> = pkg
        .granted
        .test_caps
        .iter()
        .map(|c| c.display_name())
        .collect();
    let req_caps: Vec<&str> = pkg
        .requested
        .caps
        .iter()
        .map(|c| c.display_name())
        .collect();

    let mut out = format!("name:         {}\n", pkg.name);
    out.push_str(&format!("version:      {}\n", pkg.version));
    out.push_str(&format!("source:       {}\n", pkg.source_id));
    out.push_str(&format!("checksum:     {}\n", pkg.checksum));
    out.push_str(&format!("manifest:     {}\n", pkg.manifest_path.display()));
    out.push_str(&format!("entry:        {}\n", pkg.entry_file.display()));
    out.push_str(&format!("dependencies: [{}]\n", deps.join(", ")));
    out.push_str(&format!(
        "requested:    unsafe={}, allow_ffi={}, caps=[{}]\n",
        pkg.requested.allow_unsafe,
        pkg.requested.allow_ffi,
        req_caps.join(", ")
    ));
    out.push_str(&format!(
        "granted:      unsafe={}, allow_ffi={}, caps=[{}], test_caps=[{}]\n",
        pkg.granted.allow_unsafe,
        pkg.granted.allow_ffi,
        granted_caps.join(", "),
        granted_tcaps.join(", ")
    ));
    Ok(out)
}

/// Runs capability audit across a package or workspace, optionally writing `ichor.lock`.
pub fn pkg_audit(
    manifest_path: &Path,
    write_lock: bool,
) -> Result<(PackageGraph, String, Lockfile), Diagnostic> {
    let graph = PackageGraph::resolve_with_options(
        manifest_path,
        &ResolveOptions {
            offline: false,
            locked: false,
            include_dev: true,
            ..Default::default()
        },
    )?;
    let report = format_audit_report(&graph);
    let lock = Lockfile::from_graph(&graph);
    if write_lock {
        let lock_path = graph.root_dir.join(LOCKFILE_FILENAME);
        std::fs::write(&lock_path, lock.to_toml_string()).map_err(|e| {
            manifest_err(
                &lock_path.display().to_string(),
                format!("failed to write `{}`: {}", lock_path.display(), e),
                Span::dummy(),
            )
        })?;
    }
    Ok((graph, report, lock))
}

/// Packages and publishes the current package to a configured sparse registry (or `--dry-run`).
pub fn pkg_publish(manifest_path: &Path, opts: &PublishOptions) -> Result<String, Diagnostic> {
    let manifest = Manifest::from_path(manifest_path)?;
    let reg_url = opts
        .registry
        .clone()
        .or_else(|| manifest.resolve_registry_url(None));
    publish_to_registry(
        &manifest,
        reg_url.as_deref(),
        opts.dry_run,
        opts.out_dir.as_deref(),
    )
}

/// Saves a registry Bearer token into `~/.ichor/credentials.toml` (mode `0600` on Unix)
/// without printing the secret token.
pub fn pkg_login(token: &str, registry: Option<&str>) -> Result<String, Diagnostic> {
    let path = save_registry_token(token, registry).map_err(|e| {
        manifest_err(
            "credentials.toml",
            format!("failed to save registry credentials: {}", e),
            Span::dummy(),
        )
        .with_note(
            "pass a valid non-empty Bearer token without whitespace or control characters",
            None,
        )
    })?;
    let target = registry.unwrap_or("default registry");
    Ok(format!(
        "Saved registry credentials for `{}` to `{}`\n",
        target,
        path.display()
    ))
}

/// RAII guard that restores the original `ichor.toml` bytes unless explicitly committed.
struct ManifestRollbackGuard<'a> {
    path: &'a Path,
    original: Vec<u8>,
    committed: bool,
}

impl<'a> ManifestRollbackGuard<'a> {
    fn new(path: &'a Path, original: Vec<u8>) -> Self {
        Self {
            path,
            original,
            committed: false,
        }
    }

    fn commit(&mut self) {
        self.committed = true;
    }
}

impl Drop for ManifestRollbackGuard<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::write(self.path, &self.original);
        }
    }
}

// =========================================================================
// Minimal TOML Section Editing Helpers
// =========================================================================

fn upsert_table_entry(source: &str, table_name: &str, key: &str, new_line: &str) -> String {
    let header = format!("[{}]", table_name);
    let lines: Vec<&str> = source.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    let mut found_table = false;
    let mut inserted = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == header {
            found_table = true;
            out.push(lines[i].to_string());
            i += 1;
            while i < lines.len() {
                let ltrim = lines[i].trim();
                if ltrim.starts_with('[') {
                    break;
                }
                if let Some((k, _)) = ltrim.split_once('=') {
                    if k.trim().trim_matches('"') == key {
                        out.push(new_line.to_string());
                        inserted = true;
                        i += 1;
                        continue;
                    }
                }
                out.push(lines[i].to_string());
                i += 1;
            }
            if !inserted {
                // Insert before trailing blank lines of this section
                let mut trailing = Vec::new();
                while out.last().map(|s| s.trim().is_empty()).unwrap_or(false) {
                    trailing.push(out.pop().unwrap());
                }
                out.push(new_line.to_string());
                for b in trailing.into_iter().rev() {
                    out.push(b);
                }
                inserted = true;
            }
            continue;
        }
        out.push(lines[i].to_string());
        i += 1;
    }

    if !found_table {
        if !out.is_empty() && !out.last().unwrap().trim().is_empty() {
            out.push(String::new());
        }
        out.push(header);
        out.push(new_line.to_string());
    }

    let mut res = out.join("\n");
    if !res.ends_with('\n') {
        res.push('\n');
    }
    res
}

fn remove_table_entry(source: &str, table_name: &str, key: &str) -> String {
    let header = format!("[{}]", table_name);
    let sub_header = format!("[{}.{}]", table_name, key);
    let lines: Vec<&str> = source.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == sub_header {
            i += 1;
            while i < lines.len() && !lines[i].trim().starts_with('[') {
                i += 1;
            }
            continue;
        }
        if trimmed == header {
            out.push(lines[i].to_string());
            i += 1;
            while i < lines.len() {
                let ltrim = lines[i].trim();
                if ltrim.starts_with('[') {
                    break;
                }
                if let Some((k, _)) = ltrim.split_once('=') {
                    if k.trim().trim_matches('"') == key {
                        i += 1;
                        continue;
                    }
                }
                out.push(lines[i].to_string());
                i += 1;
            }
            continue;
        }
        out.push(lines[i].to_string());
        i += 1;
    }

    let mut res = out.join("\n");
    if !res.ends_with('\n') {
        res.push('\n');
    }
    res
}

/// Helper for collecting unique direct dependency names (used by diagnostics/reporting).
#[allow(dead_code)]
fn _collect_map_keys(m: &BTreeMap<String, String>) -> Vec<String> {
    m.keys().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::publish_to_registry;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    fn fresh_temp_dir(prefix: &str) -> PathBuf {
        let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ichor_pkg_ops_{}_{}_{}",
            prefix,
            std::process::id(),
            seq
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_pkg(dir: &Path, manifest_toml: &str, lib_src: &str) -> PathBuf {
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let manifest_path = dir.join(MANIFEST_FILENAME);
        std::fs::write(&manifest_path, manifest_toml).unwrap();
        std::fs::write(dir.join("src/lib.ichor"), lib_src).unwrap();
        manifest_path
    }

    #[test]
    fn pkg_add_rolls_back_ichor_toml_on_resolution_conflict() {
        let root = fresh_temp_dir("add_rollback_conflict");
        let reg_dir = root.join("reg");
        std::fs::create_dir_all(&reg_dir).unwrap();
        let reg_url = format!("file://{}", reg_dir.display());

        // Publish shared v1.0.0 and v2.0.0
        let shared1 = write_pkg(
            &root.join("shared1"),
            "[package]\nname = \"shared\"\nversion = \"1.0.0\"\nentry = \"src/lib.ichor\"\n",
            "fn v() -> i64 { return 1; }\n",
        );
        publish_to_registry(
            &Manifest::from_path(&shared1).unwrap(),
            Some(&reg_url),
            false,
            Some(&root.join("out_s1")),
        )
        .unwrap();

        let shared2 = write_pkg(
            &root.join("shared2"),
            "[package]\nname = \"shared\"\nversion = \"2.0.0\"\nentry = \"src/lib.ichor\"\n",
            "fn v() -> i64 { return 2; }\n",
        );
        publish_to_registry(
            &Manifest::from_path(&shared2).unwrap(),
            Some(&reg_url),
            false,
            Some(&root.join("out_s2")),
        )
        .unwrap();

        // Publish dep_a v1.0.0 -> shared ^1.0, and dep_b v1.0.0 -> shared ^2.0
        let dep_a = write_pkg(
            &root.join("dep_a"),
            &format!(
                "[package]\nname = \"dep_a\"\nversion = \"1.0.0\"\nentry = \"src/lib.ichor\"\n\n[registries]\ndefault = \"{}\"\n\n[dependencies]\nshared = \"^1.0\"\n",
                reg_url
            ),
            "fn a() -> i64 { return 10; }\n",
        );
        publish_to_registry(
            &Manifest::from_path(&dep_a).unwrap(),
            Some(&reg_url),
            false,
            Some(&root.join("out_a")),
        )
        .unwrap();

        let dep_b = write_pkg(
            &root.join("dep_b"),
            &format!(
                "[package]\nname = \"dep_b\"\nversion = \"1.0.0\"\nentry = \"src/lib.ichor\"\n\n[registries]\ndefault = \"{}\"\n\n[dependencies]\nshared = \"^2.0\"\n",
                reg_url
            ),
            "fn b() -> i64 { return 20; }\n",
        );
        publish_to_registry(
            &Manifest::from_path(&dep_b).unwrap(),
            Some(&reg_url),
            false,
            Some(&root.join("out_b")),
        )
        .unwrap();

        // Create app already depending on dep_a, with distinctive formatting/comments
        let app_manifest = write_pkg(
            &root.join("app"),
            &format!(
                "# preserve-exact-bytes\n[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n\n[registries]\ndefault = \"{}\"\n\n[dependencies]\ndep_a = \"^1.0\"\n",
                reg_url
            ),
            "fn main() -> i64 { return 0; }\n",
        );
        let original_bytes = std::fs::read(&app_manifest).unwrap();

        // Adding dep_b triggers a transitive SemVer conflict on `shared` (^1.0 vs ^2.0)
        let err = pkg_add(
            &app_manifest,
            &AddOptions {
                spec: "dep_b@^1.0".to_string(),
                registry: Some(reg_url),
                ..Default::default()
            },
        )
        .expect_err("transitive SemVer conflict must fail pkg_add");
        assert!(
            !err.message.is_empty(),
            "expected diagnostic message on conflict"
        );
        assert_eq!(
            std::fs::read(&app_manifest).unwrap(),
            original_bytes,
            "ichor.toml must be rolled back byte-for-byte after pkg_add resolution failure"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pkg_add_rolls_back_ichor_toml_on_lockfile_write_failure() {
        let root = fresh_temp_dir("add_rollback_lock");
        let dep_dir = root.join("local_dep");
        write_pkg(
            &dep_dir,
            "[package]\nname = \"local_dep\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n",
            "fn f() -> i64 { return 1; }\n",
        );
        let app_dir = root.join("app");
        let app_manifest = write_pkg(
            &app_dir,
            "# exact-before-lock-fail\n[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n",
            "fn main() -> i64 { return 0; }\n",
        );
        // Make `ichor.lock` a directory so writing the lockfile fails
        std::fs::create_dir_all(app_dir.join(LOCKFILE_FILENAME)).unwrap();
        let original_bytes = std::fs::read(&app_manifest).unwrap();

        let err = pkg_add(
            &app_manifest,
            &AddOptions {
                spec: "local_dep".to_string(),
                path: Some(PathBuf::from("../local_dep")),
                ..Default::default()
            },
        )
        .expect_err("pkg_add must fail when ichor.lock cannot be written");
        assert!(err.message.contains("failed to write"));
        assert_eq!(
            std::fs::read(&app_manifest).unwrap(),
            original_bytes,
            "ichor.toml must be rolled back byte-for-byte when ichor.lock write fails"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pkg_remove_rolls_back_ichor_toml_on_resolution_and_lockfile_failure() {
        let root = fresh_temp_dir("remove_rollback");
        let ok_dep = root.join("ok_dep");
        write_pkg(
            &ok_dep,
            "[package]\nname = \"ok_dep\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n",
            "fn ok() -> i64 { return 1; }\n",
        );

        // Case 1: PackageGraph::resolve fails because another remaining dependency is broken
        let app1 = root.join("app1");
        let manifest1 = write_pkg(
            &app1,
            "# preserve-remove-resolve-fail\n[package]\nname = \"app1\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n\n[dependencies]\nok_dep = { path = \"../ok_dep\" }\nbroken_dep = { path = \"../does_not_exist\" }\n",
            "fn main() -> i64 { return 0; }\n",
        );
        let original1 = std::fs::read(&manifest1).unwrap();
        let err1 = pkg_remove(&manifest1, "ok_dep", false)
            .expect_err("pkg_remove must fail when remaining dependency fails resolution");
        assert!(!err1.message.is_empty());
        assert_eq!(
            std::fs::read(&manifest1).unwrap(),
            original1,
            "ichor.toml must be rolled back byte-for-byte after pkg_remove resolution failure"
        );

        // Case 2: ichor.lock write fails
        let app2 = root.join("app2");
        let manifest2 = write_pkg(
            &app2,
            "# preserve-remove-lock-fail\n[package]\nname = \"app2\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n\n[dependencies]\nok_dep = { path = \"../ok_dep\" }\n",
            "fn main() -> i64 { return 0; }\n",
        );
        std::fs::create_dir_all(app2.join(LOCKFILE_FILENAME)).unwrap();
        let original2 = std::fs::read(&manifest2).unwrap();
        let err2 = pkg_remove(&manifest2, "ok_dep", false)
            .expect_err("pkg_remove must fail when ichor.lock cannot be written");
        assert!(err2.message.contains("failed to write"));
        assert_eq!(
            std::fs::read(&manifest2).unwrap(),
            original2,
            "ichor.toml must be rolled back byte-for-byte when ichor.lock write fails"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
