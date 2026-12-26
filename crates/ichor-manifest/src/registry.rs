use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;

use ichor_span::{Diagnostic, Span};

use crate::semver::{Version, VersionReq};
use crate::sha256::sha256_hex;
use crate::{MANIFEST_FILENAME, Manifest};

/// Returns the Ichor home directory (`$ICHOR_HOME` or `$HOME/.ichor` or `/tmp/.ichor`).
pub fn ichor_home() -> PathBuf {
    if let Ok(custom) = std::env::var("ICHOR_HOME") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".ichor");
        }
    }
    std::env::temp_dir().join(".ichor")
}

/// Returns the cache directory for fetched Git and registry packages.
pub fn cache_dir() -> PathBuf {
    ichor_home().join("cache")
}

fn reg_err(file: &str, msg: impl Into<String>, note: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error("E0504", msg, span)
        .with_file(file)
        .with_note(note, None)
}

/// Result of fetching a Git dependency.
#[derive(Debug, Clone)]
pub struct FetchedGit {
    pub local_dir: PathBuf,
    pub resolved_rev: String,
    pub canonical_source: String,
}

/// Result of fetching a registry dependency.
#[derive(Debug, Clone)]
pub struct FetchedRegistry {
    pub name: String,
    pub version: String,
    pub local_dir: PathBuf,
    pub archive_sha256: String,
    pub canonical_source: String,
    pub requested_caps: Vec<String>,
}

/// Sparse index record for a single package version.
#[derive(Debug, Clone)]
pub struct IndexVersionRecord {
    pub name: String,
    pub vers: String,
    pub cksum: String,
    pub caps: Vec<String>,
    pub test_caps: Vec<String>,
    pub dl: Option<String>,
    pub yanked: bool,
}

/// Sparse index `config.json`.
#[derive(Debug, Clone, Default)]
pub struct IndexConfig {
    pub dl: Option<String>,
    pub api: Option<String>,
}

/// Computes the standard Cargo-style sparse index relative path for `pkg_name`.
pub fn sparse_index_rel_path(pkg_name: &str) -> String {
    let lower = pkg_name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    match bytes.len() {
        0 => lower,
        1 => format!("1/{}", lower),
        2 => format!("2/{}", lower),
        3 => format!("3/{}/{}", &lower[..1], lower),
        _ => format!("{}/{}/{}", &lower[..2], &lower[2..4], lower),
    }
}

/// Fetches a Git dependency pinned by `rev`, `tag`, or `branch` into the local cache.
#[allow(clippy::too_many_arguments)]
pub fn fetch_git_dependency(
    dep_name: &str,
    url: &str,
    rev: Option<&str>,
    tag: Option<&str>,
    branch: Option<&str>,
    offline: bool,
    manifest_file: &str,
    span: Span,
) -> Result<FetchedGit, Diagnostic> {
    let git_cache = cache_dir().join("git");
    std::fs::create_dir_all(&git_cache).map_err(|e| {
        reg_err(
            manifest_file,
            format!("failed to create git cache directory `{}`: {}", git_cache.display(), e),
            "check filesystem permissions or set `ICHOR_HOME` to a writable directory",
            span,
        )
    })?;

    let spec_key = format!(
        "{}|{}|{}|{}",
        url,
        rev.unwrap_or(""),
        tag.unwrap_or(""),
        branch.unwrap_or("")
    );
    let cache_key = &sha256_hex(spec_key.as_bytes())[..16];
    let safe_name: String = dep_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    let repo_dir = git_cache.join(format!("{}-{}", safe_name, cache_key));

    let is_local_fs = Path::new(url).exists() || url.starts_with("file://");

    if !repo_dir.join(".git").exists() {
        if offline && !is_local_fs {
            return Err(reg_err(
                manifest_file,
                format!(
                    "offline mode: git dependency `{}` from `{}` is not present in cache `{}`",
                    dep_name,
                    url,
                    repo_dir.display()
                ),
                format!(
                    "run `ichor pkg fetch` while online to populate the cache for `{}`",
                    dep_name
                ),
                span,
            ));
        }
        let clone_out = Command::new("git")
            .arg("clone")
            .arg("--quiet")
            .arg(url)
            .arg(&repo_dir)
            .output()
            .map_err(|e| {
                reg_err(
                    manifest_file,
                    format!("failed to invoke `git` for dependency `{}`: {}", dep_name, e),
                    "ensure `git` is installed and available on PATH",
                    span,
                )
            })?;
        if !clone_out.status.success() {
            let stderr = String::from_utf8_lossy(&clone_out.stderr);
            return Err(reg_err(
                manifest_file,
                format!(
                    "failed to clone git dependency `{}` from `{}`: {}",
                    dep_name,
                    url,
                    stderr.trim()
                ),
                format!(
                    "verify the `git` URL for `{}` in `ichor.toml` or check network connectivity",
                    dep_name
                ),
                span,
            ));
        }
    } else if !offline {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .arg("fetch")
            .arg("--all")
            .arg("--tags")
            .arg("--quiet")
            .output();
    }

    // Checkout requested rev, tag, or branch.
    let target_ref = rev.or(tag).or(branch);
    if let Some(git_ref) = target_ref {
        let co = Command::new("git")
            .arg("-C")
            .arg(&repo_dir)
            .arg("checkout")
            .arg("--quiet")
            .arg(git_ref)
            .output()
            .map_err(|e| {
                reg_err(
                    manifest_file,
                    format!("failed to run `git checkout` for `{}`: {}", dep_name, e),
                    "ensure `git` is installed and available on PATH",
                    span,
                )
            })?;
        if !co.status.success() {
            // Try origin/<branch> for remote branches
            let co2 = Command::new("git")
                .arg("-C")
                .arg(&repo_dir)
                .arg("checkout")
                .arg("--quiet")
                .arg(format!("origin/{}", git_ref))
                .output();
            if !co2.map(|o| o.status.success()).unwrap_or(false) {
                let stderr = String::from_utf8_lossy(&co.stderr);
                return Err(reg_err(
                    manifest_file,
                    format!(
                        "failed to checkout ref `{}` for git dependency `{}`: {}",
                        git_ref,
                        dep_name,
                        stderr.trim()
                    ),
                    format!(
                        "check that tag/branch/rev `{}` exists in `{}` and update `[dependencies.{}]` in `ichor.toml`",
                        git_ref, url, dep_name
                    ),
                    span,
                ));
            }
        }
    }

    let rev_out = Command::new("git")
        .arg("-C")
        .arg(&repo_dir)
        .arg("rev-parse")
        .arg("HEAD")
        .output()
        .map_err(|e| {
            reg_err(
                manifest_file,
                format!("failed to resolve HEAD commit for `{}`: {}", dep_name, e),
                "ensure the git repository has at least one commit",
                span,
            )
        })?;
    if !rev_out.status.success() {
        return Err(reg_err(
            manifest_file,
            format!("failed to resolve HEAD commit for git dependency `{}`", dep_name),
            "ensure the git repository is valid and has commits",
            span,
        ));
    }
    let resolved_rev = String::from_utf8_lossy(&rev_out.stdout).trim().to_string();
    let canonical_source = format!("git+{}#{}", url, resolved_rev);

    Ok(FetchedGit {
        local_dir: repo_dir,
        resolved_rev,
        canonical_source,
    })
}

/// Fetches and resolves a package from a sparse HTTP or `file://` registry index.
/// Verifies SHA-256 of the downloaded archive BEFORE unpacking.
#[allow(clippy::too_many_arguments)]
pub fn fetch_registry_dependency(
    dep_name: &str,
    version_req_str: &str,
    index_url: &str,
    pinned_version: Option<&str>,
    expected_sha256: Option<&str>,
    offline: bool,
    manifest_file: &str,
    span: Span,
) -> Result<FetchedRegistry, Diagnostic> {
    let req = VersionReq::parse(version_req_str).map_err(|e| {
        reg_err(
            manifest_file,
            format!(
                "invalid SemVer constraint `{}` for dependency `{}`: {}",
                version_req_str, dep_name, e
            ),
            format!(
                "update the version constraint for `{}` in `ichor.toml` (e.g. `\"^1.0\"`)",
                dep_name
            ),
            span,
        )
    })?;

    let reg_cache = cache_dir().join("registry");
    std::fs::create_dir_all(&reg_cache).map_err(|e| {
        reg_err(
            manifest_file,
            format!("failed to create registry cache directory: {}", e),
            "check filesystem permissions or set `ICHOR_HOME`",
            span,
        )
    })?;

    let base_url = index_url.trim_end_matches('/');
    let idx_hash = &sha256_hex(base_url.as_bytes())[..12];

    // If pinned_version and expected_sha256 are known and already unpacked in cache, check cache first!
    if let (Some(pv), Some(exp_sha)) = (pinned_version, expected_sha256) {
        let bare_sha = exp_sha.strip_prefix("sha256:").unwrap_or(exp_sha);
        let short = &bare_sha[..bare_sha.len().min(12)];
        let cached_pkg_dir = reg_cache
            .join("src")
            .join(idx_hash)
            .join(format!("{}-{}-{}", dep_name, pv, short));
        let cached_archive = reg_cache
            .join("archives")
            .join(idx_hash)
            .join(format!("{}-{}.tar.gz", dep_name, pv));

        if cached_pkg_dir.join(MANIFEST_FILENAME).is_file() && cached_archive.is_file() {
            // Verify cached archive SHA-256
            let bytes = std::fs::read(&cached_archive).unwrap_or_default();
            let actual_archive_sha = sha256_hex(&bytes);
            if actual_archive_sha == bare_sha || offline {
                if actual_archive_sha != bare_sha {
                    return Err(reg_err(
                        manifest_file,
                        format!(
                            "SHA-256 checksum mismatch for cached archive of `{}` v{}: expected `{}`, found `{}`",
                            dep_name, pv, bare_sha, actual_archive_sha
                        ),
                        format!(
                            "delete the corrupted cache at `{}` and run `ichor pkg fetch`",
                            cached_archive.display()
                        ),
                        span,
                    ));
                }
                return Ok(FetchedRegistry {
                    name: dep_name.to_string(),
                    version: pv.to_string(),
                    local_dir: cached_pkg_dir,
                    archive_sha256: format!("sha256:{}", actual_archive_sha),
                    canonical_source: format!("registry+{}", base_url),
                    requested_caps: Vec::new(),
                });
            }
        }
    }

    // Fetch index metadata (from cache if offline, or from registry)
    let index_cache_file = reg_cache
        .join("index")
        .join(idx_hash)
        .join(format!("{}.json", dep_name));
    let config_cache_file = reg_cache.join("index").join(idx_hash).join("config.json");

    let (config_text, index_text) = if offline {
        let idx = std::fs::read_to_string(&index_cache_file).map_err(|_| {
            reg_err(
                manifest_file,
                format!(
                    "offline mode: sparse registry index metadata for `{}` is not cached",
                    dep_name
                ),
                format!(
                    "run `ichor pkg fetch` while online to cache `{}` from `{}`",
                    dep_name, base_url
                ),
                span,
            )
        })?;
        let cfg = std::fs::read_to_string(&config_cache_file).unwrap_or_default();
        (cfg, idx)
    } else {
        let cfg_url = format!("{}/config.json", base_url);
        let cfg = fetch_url_bytes(&cfg_url)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default();
        if !cfg.is_empty() {
            if let Some(p) = config_cache_file.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            let _ = std::fs::write(&config_cache_file, &cfg);
        }

        let sparse_rel = sparse_index_rel_path(dep_name);
        let primary_url = format!("{}/{}", base_url, sparse_rel);
        let fallback_url = format!("{}/index/{}.json", base_url, dep_name);
        let raw_bytes = fetch_url_bytes(&primary_url)
            .or_else(|_| fetch_url_bytes(&fallback_url))
            .map_err(|e| {
                reg_err(
                    manifest_file,
                    format!(
                        "failed to fetch package `{}` from sparse registry `{}`: {}",
                        dep_name, base_url, e
                    ),
                    format!(
                        "verify package name `{}` and registry URL `{}` in `[registries]` of `ichor.toml`",
                        dep_name, base_url
                    ),
                    span,
                )
            })?;
        let idx = String::from_utf8(raw_bytes).map_err(|_| {
            reg_err(
                manifest_file,
                format!("registry index for `{}` is not valid UTF-8", dep_name),
                "verify the registry server returns UTF-8 NDJSON or JSON records",
                span,
            )
        })?;
        if let Some(p) = index_cache_file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let _ = std::fs::write(&index_cache_file, &idx);
        (cfg, idx)
    };

    let index_cfg = parse_index_config(&config_text);
    let records = parse_index_records(&index_text, dep_name, manifest_file, span)?;

    // Select matching version (pinned_version takes precedence if it still satisfies req)
    let mut matching: Vec<(Version, &IndexVersionRecord)> = Vec::new();
    for rec in &records {
        if rec.yanked {
            continue;
        }
        if let Ok(v) = Version::parse(&rec.vers) {
            if req.matches(&v) {
                matching.push((v, rec));
            }
        }
    }
    matching.sort_by(|a, b| a.0.cmp(&b.0));

    let chosen = if let Some(pv) = pinned_version {
        matching
            .iter()
            .find(|(_, r)| r.vers == pv)
            .or_else(|| matching.last())
    } else {
        matching.last()
    };

    let Some((_, record)) = chosen else {
        let available: Vec<&str> = records.iter().map(|r| r.vers.as_str()).collect();
        return Err(reg_err(
            manifest_file,
            format!(
                "no version of `{}` in registry `{}` matches constraint `{}` (available: [{}])",
                dep_name,
                base_url,
                version_req_str,
                available.join(", ")
            ),
            format!(
                "relax the version constraint for `{}` in `ichor.toml` or run `ichor pkg info {}`",
                dep_name, dep_name
            ),
            span,
        ));
    };

    let expected_hex = record.cksum.strip_prefix("sha256:").unwrap_or(&record.cksum);
    let short_sha = &expected_hex[..expected_hex.len().min(12)];
    let archive_dir = reg_cache.join("archives").join(idx_hash);
    let archive_path = archive_dir.join(format!("{}-{}.tar.gz", dep_name, record.vers));
    let extract_dir = reg_cache
        .join("src")
        .join(idx_hash)
        .join(format!("{}-{}-{}", dep_name, record.vers, short_sha));

    // Download archive if not already cached
    let archive_bytes = if archive_path.is_file() {
        std::fs::read(&archive_path).map_err(|e| {
            reg_err(
                manifest_file,
                format!("failed to read cached archive `{}`: {}", archive_path.display(), e),
                "run `ichor pkg fetch` to re-download the package archive",
                span,
            )
        })?
    } else {
        if offline {
            return Err(reg_err(
                manifest_file,
                format!(
                    "offline mode: archive for `{}` v{} is not present in cache",
                    dep_name, record.vers
                ),
                format!("run `ichor pkg fetch` while online to download `{}`", dep_name),
                span,
            ));
        }
        let dl_url = resolve_download_url(base_url, &index_cfg, record);
        let bytes = fetch_url_bytes(&dl_url).map_err(|e| {
            reg_err(
                manifest_file,
                format!(
                    "failed to download `{}` v{} from `{}`: {}",
                    dep_name, record.vers, dl_url, e
                ),
                "check registry availability or retry with `ichor pkg fetch`",
                span,
            )
        })?;
        std::fs::create_dir_all(&archive_dir).map_err(|e| {
            reg_err(
                manifest_file,
                format!("failed to create archive cache dir: {}", e),
                "check filesystem permissions",
                span,
            )
        })?;
        // GUARDRAIL: Verify SHA-256 BEFORE persisting/unpacking!
        let actual_hex = sha256_hex(&bytes);
        if actual_hex != expected_hex {
            return Err(reg_err(
                manifest_file,
                format!(
                    "SHA-256 verification failed for `{}` v{} before unpacking: index expected `{}`, downloaded archive has `{}`",
                    dep_name, record.vers, expected_hex, actual_hex
                ),
                "refusing to unpack potentially tampered archive; verify the registry index checksum",
                span,
            ));
        }
        std::fs::write(&archive_path, &bytes).map_err(|e| {
            reg_err(
                manifest_file,
                format!("failed to write cached archive: {}", e),
                "check filesystem permissions",
                span,
            )
        })?;
        bytes
    };

    // Always verify SHA-256 before unpacking (even for cached archives)
    let actual_hex = sha256_hex(&archive_bytes);
    if actual_hex != expected_hex {
        return Err(reg_err(
            manifest_file,
            format!(
                "SHA-256 verification failed for `{}` v{} before unpacking: expected `{}`, got `{}`",
                dep_name, record.vers, expected_hex, actual_hex
            ),
            format!(
                "remove tampered cache file `{}` and run `ichor pkg fetch`",
                archive_path.display()
            ),
            span,
        ));
    }

    if let Some(lock_sha) = expected_sha256 {
        let lock_bare = lock_sha.strip_prefix("sha256:").unwrap_or(lock_sha);
        if actual_hex != lock_bare {
            return Err(reg_err(
                manifest_file,
                format!(
                    "lockfile SHA-256 mismatch for `{}` v{}: `ichor.lock` pins `{}`, but archive has `{}`",
                    dep_name, record.vers, lock_bare, actual_hex
                ),
                "run `ichor pkg lock` to intentionally update `ichor.lock`, or verify your registry source",
                span,
            ));
        }
    }

    if !extract_dir.join(MANIFEST_FILENAME).is_file() {
        unpack_tar_archive(&archive_path, &extract_dir, dep_name, manifest_file, span)?;
    }

    Ok(FetchedRegistry {
        name: dep_name.to_string(),
        version: record.vers.clone(),
        local_dir: extract_dir,
        archive_sha256: format!("sha256:{}", actual_hex),
        canonical_source: format!("registry+{}", base_url),
        requested_caps: record.caps.clone(),
    })
}

fn resolve_download_url(
    base_url: &str,
    cfg: &IndexConfig,
    rec: &IndexVersionRecord,
) -> String {
    if let Some(direct) = &rec.dl {
        if direct.starts_with("http://")
            || direct.starts_with("https://")
            || direct.starts_with("file://")
        {
            return direct.clone();
        }
        return format!("{}/{}", base_url, direct.trim_start_matches('/'));
    }
    if let Some(dl_tmpl) = &cfg.dl {
        if dl_tmpl.contains("{crate}") || dl_tmpl.contains("{version}") {
            return dl_tmpl
                .replace("{crate}", &rec.name)
                .replace("{version}", &rec.vers);
        }
        return format!(
            "{}/{}/{}/download",
            dl_tmpl.trim_end_matches('/'),
            rec.name,
            rec.vers
        );
    }
    format!("{}/dl/{}/{}.tar.gz", base_url, rec.name, rec.vers)
}

/// Packs a package directory into a `.tar.gz` archive and returns its bytes and SHA-256 hex.
pub fn pack_package_archive(pkg_dir: &Path, out_archive: &Path) -> Result<(Vec<u8>, String), String> {
    if let Some(p) = out_archive.parent() {
        std::fs::create_dir_all(p)
            .map_err(|e| format!("failed to create output directory `{}`: {}", p.display(), e))?;
    }
    let status = Command::new("tar")
        .arg("-czf")
        .arg(out_archive)
        .arg("--exclude=.git")
        .arg("--exclude=target")
        .arg("--exclude=.ichor-cache")
        .arg("--exclude=ichor.lock")
        .arg("-C")
        .arg(pkg_dir)
        .arg(".")
        .output()
        .map_err(|e| format!("failed to invoke `tar` to package crate: {}", e))?;
    if !status.status.success() {
        return Err(format!(
            "tar failed while packaging `{}`: {}",
            pkg_dir.display(),
            String::from_utf8_lossy(&status.stderr).trim()
        ));
    }
    let bytes = std::fs::read(out_archive)
        .map_err(|e| format!("failed to read created archive `{}`: {}", out_archive.display(), e))?;
    let hash = sha256_hex(&bytes);
    Ok((bytes, hash))
}

fn unpack_tar_archive(
    archive_path: &Path,
    extract_dir: &Path,
    dep_name: &str,
    manifest_file: &str,
    span: Span,
) -> Result<(), Diagnostic> {
    let tmp_dir = extract_dir.with_extension("tmp_unpack");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).map_err(|e| {
        reg_err(
            manifest_file,
            format!("failed to create unpack dir `{}`: {}", tmp_dir.display(), e),
            "check filesystem permissions",
            span,
        )
    })?;

    // Try gzipped tar first, then plain tar
    let out = Command::new("tar")
        .arg("-xzf")
        .arg(archive_path)
        .arg("-C")
        .arg(&tmp_dir)
        .output()
        .map_err(|e| {
            reg_err(
                manifest_file,
                format!("failed to invoke `tar` to unpack `{}`: {}", dep_name, e),
                "ensure `tar` is installed on PATH",
                span,
            )
        })?;

    if !out.status.success() {
        let out_plain = Command::new("tar")
            .arg("-xf")
            .arg(archive_path)
            .arg("-C")
            .arg(&tmp_dir)
            .output();
        if !out_plain.map(|o| o.status.success()).unwrap_or(false) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(reg_err(
                manifest_file,
                format!(
                    "failed to unpack archive for `{}`: {}",
                    dep_name,
                    String::from_utf8_lossy(&out.stderr).trim()
                ),
                "verify the registry serves a valid `.tar.gz` or `.tar` package archive",
                span,
            ));
        }
    }

    // If archive extracted into a single nested directory containing ichor.toml, flatten it.
    let actual_root = if tmp_dir.join(MANIFEST_FILENAME).is_file() {
        tmp_dir.clone()
    } else {
        let mut sub_root = None;
        if let Ok(entries) = std::fs::read_dir(&tmp_dir) {
            for e in entries.flatten() {
                if e.path().join(MANIFEST_FILENAME).is_file() {
                    sub_root = Some(e.path());
                    break;
                }
            }
        }
        sub_root.unwrap_or_else(|| tmp_dir.clone())
    };

    if let Some(p) = extract_dir.parent() {
        let _ = std::fs::create_dir_all(p);
    }
    let _ = std::fs::remove_dir_all(extract_dir);
    std::fs::rename(&actual_root, extract_dir).map_err(|e| {
        reg_err(
            manifest_file,
            format!(
                "failed to finalize unpacked package `{}` into `{}`: {}",
                dep_name,
                extract_dir.display(),
                e
            ),
            "check filesystem permissions",
            span,
        )
    })?;
    let _ = std::fs::remove_dir_all(&tmp_dir);
    Ok(())
}

/// Publishes a package to a `file://` local sparse registry, HTTP sparse registry, or dry-run output.
pub fn publish_to_registry(
    manifest: &Manifest,
    registry_url: Option<&str>,
    dry_run: bool,
    out_dir: Option<&Path>,
) -> Result<String, Diagnostic> {
    let file_str = manifest.manifest_path.display().to_string();
    let Some(pkg) = &manifest.package else {
        return Err(reg_err(
            &file_str,
            "cannot publish a virtual workspace manifest without a `[package]` section",
            "run `ichor pkg publish` inside a member package directory or pass `--manifest-path <member>/ichor.toml`",
            Span::dummy(),
        ));
    };

    let target_dir = out_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(|| manifest.root_dir.join("target").join("package"));
    let archive_name = format!("{}-{}.tar.gz", pkg.name, pkg.version);
    let archive_path = target_dir.join(&archive_name);

    let (bytes, sha) = pack_package_archive(&manifest.root_dir, &archive_path).map_err(|e| {
        reg_err(
            &file_str,
            e,
            "ensure package directory is readable and `tar` is installed",
            Span::dummy(),
        )
    })?;

    let req_caps = manifest.requested_capabilities();
    let caps_json: Vec<String> = req_caps
        .caps
        .iter()
        .map(|c| format!("\"{}\"", c.display_name()))
        .collect();
    let test_caps_json: Vec<String> = req_caps
        .test_caps
        .iter()
        .map(|c| format!("\"{}\"", c.display_name()))
        .collect();

    let index_line = format!(
        "{{\"name\":\"{}\",\"vers\":\"{}\",\"cksum\":\"{}\",\"caps\":[{}],\"test_caps\":[{}],\"yanked\":false}}",
        escape_json(&pkg.name),
        escape_json(&pkg.version),
        sha,
        caps_json.join(","),
        test_caps_json.join(","),
    );

    if dry_run {
        return Ok(format!(
            "Dry run: packaged `{}` v{} ({} bytes)\n  archive: {}\n  sha256:  {}\n  index:   {}\n",
            pkg.name,
            pkg.version,
            bytes.len(),
            archive_path.display(),
            sha,
            index_line
        ));
    }

    let Some(reg_url) = registry_url else {
        return Err(reg_err(
            &file_str,
            format!(
                "no registry URL configured for publishing `{}` v{}",
                pkg.name, pkg.version
            ),
            "pass `--registry <url>`, set `ICHOR_REGISTRY`, or add `[registries]\ndefault = \"...\"` in `ichor.toml` (or use `--dry-run`)",
            Span::dummy(),
        ));
    };

    if let Some(local_path) = reg_url.strip_prefix("file://") {
        let reg_root = PathBuf::from(local_path);
        let dl_path = reg_root
            .join("dl")
            .join(&pkg.name)
            .join(format!("{}.tar.gz", pkg.version));
        if let Some(p) = dl_path.parent() {
            std::fs::create_dir_all(p).map_err(|e| {
                reg_err(
                    &file_str,
                    format!("failed to create registry dl dir: {}", e),
                    "check write permissions on the local registry directory",
                    Span::dummy(),
                )
            })?;
        }
        std::fs::write(&dl_path, &bytes).map_err(|e| {
            reg_err(
                &file_str,
                format!("failed to write archive to local registry: {}", e),
                "check write permissions on the local registry directory",
                Span::dummy(),
            )
        })?;
        let rel_idx = sparse_index_rel_path(&pkg.name);
        let idx_path = reg_root.join(&rel_idx);
        if let Some(p) = idx_path.parent() {
            std::fs::create_dir_all(p).map_err(|e| {
                reg_err(
                    &file_str,
                    format!("failed to create sparse index dir: {}", e),
                    "check write permissions on the local registry directory",
                    Span::dummy(),
                )
            })?;
        }
        let mut existing = std::fs::read_to_string(&idx_path).unwrap_or_default();
        if !existing.is_empty() && !existing.ends_with('\n') {
            existing.push('\n');
        }
        existing.push_str(&index_line);
        existing.push('\n');
        std::fs::write(&idx_path, existing).map_err(|e| {
            reg_err(
                &file_str,
                format!("failed to update sparse index `{}`: {}", idx_path.display(), e),
                "check write permissions on the local registry directory",
                Span::dummy(),
            )
        })?;
        return Ok(format!(
            "Published `{}` v{} to `{}`\n  sha256: sha256:{}\n",
            pkg.name, pkg.version, reg_url, sha
        ));
    }

    if reg_url.starts_with("http://") {
        let publish_url = format!(
            "{}/api/v1/packages/{}/{}/publish",
            reg_url.trim_end_matches('/'),
            pkg.name,
            pkg.version
        );
        http_put_bytes(&publish_url, &bytes, &index_line).map_err(|e| {
            reg_err(
                &file_str,
                format!(
                    "failed to publish `{}` v{} to `{}`: {}",
                    pkg.name, pkg.version, publish_url, e
                ),
                "verify the registry server accepts `PUT /api/v1/packages/<name>/<ver>/publish` or use `--dry-run`",
                Span::dummy(),
            )
        })?;
        return Ok(format!(
            "Published `{}` v{} to `{}`\n  sha256: sha256:{}\n",
            pkg.name, pkg.version, reg_url, sha
        ));
    }

    Err(reg_err(
        &file_str,
        format!("unsupported registry URL scheme `{}` for publish", reg_url),
        "use `http://...`, `file://...`, or `--dry-run`",
        Span::dummy(),
    ))
}

/// Fetches raw bytes from `file://`, `http://`, or `https://` (via `curl` fallback).
pub fn fetch_url_bytes(url: &str) -> Result<Vec<u8>, String> {
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read(path)
            .map_err(|e| format!("failed to read `{}`: {}", path, e));
    }
    if let Some(rest) = url.strip_prefix("http://") {
        return http_get_bytes(rest);
    }
    if url.starts_with("https://") {
        let out = Command::new("curl")
            .arg("-fsSL")
            .arg(url)
            .output()
            .map_err(|e| format!("failed to invoke `curl` for `{}`: {}", url, e))?;
        if !out.status.success() {
            return Err(format!(
                "curl failed for `{}`: {}",
                url,
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        return Ok(out.stdout);
    }
    Err(format!("unsupported URL scheme `{}`", url))
}

fn parse_http_host_path(rest: &str) -> (&str, String, &str) {
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };
    (host_port, addr, path)
}

fn http_get_bytes(rest: &str) -> Result<Vec<u8>, String> {
    let (host_header, addr, path) = parse_http_host_path(rest);
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("failed to connect to `{}`: {}", addr, e))?;
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ichor-pkg/0.1.0\r\nConnection: close\r\n\r\n",
        path, host_header
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("failed to write HTTP request: {}", e))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("failed to read HTTP response: {}", e))?;
    parse_http_response(&raw)
}

fn http_put_bytes(url: &str, body: &[u8], metadata_header: &str) -> Result<Vec<u8>, String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("expected http:// URL, got `{}`", url))?;
    let (host_header, addr, path) = parse_http_host_path(rest);
    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("failed to connect to `{}`: {}", addr, e))?;
    let header = format!(
        "PUT {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ichor-pkg/0.1.0\r\nContent-Type: application/gzip\r\nX-Ichor-Metadata: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        path,
        host_header,
        metadata_header,
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body))
        .map_err(|e| format!("failed to send HTTP PUT request: {}", e))?;
    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("failed to read HTTP PUT response: {}", e))?;
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<Vec<u8>, String> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response (missing header terminator)".to_string())?;
    let header_str = String::from_utf8_lossy(&raw[..sep]);
    let mut lines = header_str.lines();
    let status_line = lines
        .next()
        .ok_or_else(|| "empty HTTP status line".to_string())?;
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid HTTP status line `{}`", status_line))?;
    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP {} ({})", status_code, status_line.trim()));
    }
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }
    let body = &raw[sep + 4..];
    if is_chunked {
        decode_chunked_body(body)
    } else {
        Ok(body.to_vec())
    }
}

fn decode_chunked_body(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(pos) = data.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&data[..pos])
            .map_err(|_| "invalid chunked encoding".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("invalid chunk size `{}`", size_str))?;
        data = &data[pos + 2..];
        if size == 0 {
            break;
        }
        if data.len() < size {
            return Err("truncated HTTP chunk".to_string());
        }
        out.extend_from_slice(&data[..size]);
        data = &data[size..];
        if data.starts_with(b"\r\n") {
            data = &data[2..];
        }
    }
    Ok(out)
}

// =========================================================================
// Minimal Zero-Dependency JSON Parser for Sparse Index Records
// =========================================================================

#[derive(Debug, Clone)]
enum JsonVal {
    Str(String),
    Bool(bool),
    Null,
    #[allow(dead_code)]
    Num(String),
    Array(Vec<JsonVal>),
    Object(BTreeMap<String, JsonVal>),
}

impl JsonVal {
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonVal::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonVal::Bool(b) => Some(*b),
            _ => None,
        }
    }
    fn as_str_array(&self) -> Vec<String> {
        match self {
            JsonVal::Array(items) => items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonVal, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => self.parse_string().map(JsonVal::Str),
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b't') => self.expect_lit("true").map(|_| JsonVal::Bool(true)),
            Some(b'f') => self.expect_lit("false").map(|_| JsonVal::Bool(false)),
            Some(b'n') => self.expect_lit("null").map(|_| JsonVal::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            other => Err(format!("unexpected JSON token `{:?}` at byte {}", other, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &str) -> Result<(), String> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(format!("expected `{}` at byte {}", lit, self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err("expected `\"`".into());
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape in JSON string".into());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    _ => out.push(esc as char),
                }
            } else {
                out.push(b as char);
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && matches!(
                self.bytes[self.pos],
                b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9'
            )
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("0");
        Ok(JsonVal::Num(s.to_string()))
    }

    fn parse_array(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JsonVal::Array(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Array(items));
                }
                _ => return Err("expected `,` or `]` in JSON array".into()),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(JsonVal::Object(map));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("expected `:` in JSON object".into());
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Object(map));
                }
                _ => return Err("expected `,` or `}` in JSON object".into()),
            }
        }
    }
}

fn parse_index_config(text: &str) -> IndexConfig {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return IndexConfig::default();
    }
    let mut p = JsonParser::new(trimmed);
    if let Ok(JsonVal::Object(map)) = p.parse_value() {
        return IndexConfig {
            dl: map.get("dl").and_then(|v| v.as_str()).map(str::to_string),
            api: map.get("api").and_then(|v| v.as_str()).map(str::to_string),
        };
    }
    IndexConfig::default()
}

fn json_obj_to_record(
    map: &BTreeMap<String, JsonVal>,
    default_name: &str,
) -> Result<IndexVersionRecord, String> {
    let name = map
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or(default_name)
        .to_string();
    let vers = map
        .get("vers")
        .or_else(|| map.get("version"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing `vers` field in registry index record for `{}`", name))?
        .to_string();
    let cksum = map
        .get("cksum")
        .or_else(|| map.get("checksum"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing `cksum` field in registry index record for `{}` v{}", name, vers))?
        .to_string();
    let caps = map
        .get("caps")
        .map(|v| v.as_str_array())
        .unwrap_or_default();
    let test_caps = map
        .get("test_caps")
        .map(|v| v.as_str_array())
        .unwrap_or_default();
    let dl = map.get("dl").and_then(|v| v.as_str()).map(str::to_string);
    let yanked = map
        .get("yanked")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    Ok(IndexVersionRecord {
        name,
        vers,
        cksum,
        caps,
        test_caps,
        dl,
        yanked,
    })
}

fn parse_index_records(
    text: &str,
    dep_name: &str,
    manifest_file: &str,
    span: Span,
) -> Result<Vec<IndexVersionRecord>, Diagnostic> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    // Support JSON array `[ {...}, {...} ]` OR Cargo-style NDJSON (one JSON object per line)
    if trimmed.starts_with('[') {
        let mut p = JsonParser::new(trimmed);
        let val = p.parse_value().map_err(|e| {
            reg_err(
                manifest_file,
                format!("failed to parse registry index JSON for `{}`: {}", dep_name, e),
                "verify the registry serves valid JSON or NDJSON",
                span,
            )
        })?;
        if let JsonVal::Array(arr) = val {
            for item in arr {
                if let JsonVal::Object(map) = item {
                    records.push(json_obj_to_record(&map, dep_name).map_err(|e| {
                        reg_err(manifest_file, e, "check registry index schema", span)
                    })?);
                }
            }
        }
    } else {
        for line in trimmed.lines() {
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            let mut p = JsonParser::new(l);
            let val = p.parse_value().map_err(|e| {
                reg_err(
                    manifest_file,
                    format!(
                        "failed to parse sparse index NDJSON line for `{}`: {}",
                        dep_name, e
                    ),
                    "verify each line in the sparse index is a valid JSON object",
                    span,
                )
            })?;
            if let JsonVal::Object(map) = val {
                records.push(json_obj_to_record(&map, dep_name).map_err(|e| {
                    reg_err(manifest_file, e, "check sparse index record fields", span)
                })?);
            }
        }
    }
    Ok(records)
}

fn escape_json(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
