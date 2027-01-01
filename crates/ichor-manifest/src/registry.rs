use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpStream, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use flate2::read::GzDecoder;
use ichor_span::{Diagnostic, Span};
use tar::{Archive, EntryType};

use crate::semver::{Version, VersionReq};
use crate::sha256::sha256_hex;
use crate::toml_parser::parse_toml;
use crate::{DependencySource, MANIFEST_FILENAME, Manifest};

/// Maximum total uncompressed bytes allowed when unpacking a package archive (100 MiB).
pub const MAX_UNPACK_BYTES: u64 = 100 * 1024 * 1024;
/// Maximum number of tar entries allowed when unpacking a package archive.
pub const MAX_UNPACK_ENTRIES: usize = 10_000;
/// Maximum HTTP/HTTPS response size allowed in bytes (100 MiB).
pub const MAX_HTTP_RESPONSE_BYTES: usize = 100 * 1024 * 1024;

const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_IO_TIMEOUT: Duration = Duration::from_secs(30);
const CURL_CONNECT_TIMEOUT_SECS: &str = "15";
const CURL_MAX_TIME_SECS: &str = "120";
const CURL_MAX_FILESIZE_BYTES: &str = "104857600";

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

/// Returns the path to the user's registry credentials file (`~/.ichor/credentials.toml`).
pub fn credentials_path() -> PathBuf {
    ichor_home().join("credentials.toml")
}

/// Validates a registry Bearer token (non-empty, no whitespace or control/CRLF characters).
pub fn validate_auth_token(token: &str) -> Result<&str, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err("registry token cannot be empty".to_string());
    }
    if trimmed
        .chars()
        .any(|c| c == '\r' || c == '\n' || c.is_control() || c.is_whitespace())
    {
        return Err(
            "registry token contains forbidden whitespace, control, or CRLF characters".to_string(),
        );
    }
    Ok(trimmed)
}

fn redact_token(msg: &str, token: Option<&str>) -> String {
    match token {
        Some(tok) if !tok.is_empty() => msg.replace(tok, "[REDACTED]"),
        _ => msg.to_string(),
    }
}

/// Saves a registry Bearer token to `~/.ichor/credentials.toml` with `0600` permissions on Unix.
pub fn save_registry_token(token: &str, registry_url: Option<&str>) -> Result<PathBuf, String> {
    let clean_token = validate_auth_token(token)?;
    let path = credentials_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "failed to create credentials directory `{}`: {}",
                parent.display(),
                e
            )
        })?;
    }

    let mut default_token: Option<String> = None;
    let mut per_registry: BTreeMap<String, String> = BTreeMap::new();

    if path.is_file() {
        if let Ok(existing) = std::fs::read_to_string(&path) {
            if let Ok(doc) = parse_toml(&existing, &path.display().to_string()) {
                if let Some(reg_tbl) = doc.tables.get("registry") {
                    if let Some(tok) = reg_tbl.get("token").and_then(|v| v.as_str()) {
                        default_token = Some(tok.to_string());
                    }
                }
                if let Some(regs_tbl) = doc.tables.get("registries") {
                    for (k, v) in regs_tbl {
                        if let Some(tok) = v.as_str() {
                            per_registry.insert(k.trim_end_matches('/').to_string(), tok.to_string());
                        }
                    }
                }
                if let Some(entries) = doc.array_tables.get("registries") {
                    for tbl in entries {
                        if let (Some(u), Some(t)) = (
                            tbl.get("url").and_then(|v| v.as_str()),
                            tbl.get("token").and_then(|v| v.as_str()),
                        ) {
                            per_registry.insert(u.trim_end_matches('/').to_string(), t.to_string());
                        }
                    }
                }
            }
        }
    }

    if let Some(url) = registry_url {
        let norm = url.trim().trim_end_matches('/');
        if norm.is_empty() || norm.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err("invalid registry URL for credentials".to_string());
        }
        per_registry.insert(norm.to_string(), clean_token.to_string());
    } else {
        default_token = Some(clean_token.to_string());
    }

    let mut out = String::from("# Ichor registry credentials — keep private (mode 0600).\n");
    if let Some(tok) = &default_token {
        out.push_str("\n[registry]\n");
        out.push_str(&format!("token = \"{}\"\n", escape_json(tok)));
    }
    for (url, tok) in &per_registry {
        out.push_str("\n[[registries]]\n");
        out.push_str(&format!("url = \"{}\"\n", escape_json(url)));
        out.push_str(&format!("token = \"{}\"\n", escape_json(tok)));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("failed to open `{}`: {}", path.display(), e))?;
        f.write_all(out.as_bytes())
            .map_err(|e| format!("failed to write `{}`: {}", path.display(), e))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to set 0600 permissions on `{}`: {}", path.display(), e))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, out.as_bytes())
            .map_err(|e| format!("failed to write `{}`: {}", path.display(), e))?;
    }

    Ok(path)
}

/// Resolves a Bearer token for `url` from `ICHOR_REGISTRY_TOKEN` or `~/.ichor/credentials.toml`.
pub fn load_registry_token(url: &str) -> Option<String> {
    if let Ok(env_tok) = std::env::var("ICHOR_REGISTRY_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() && validate_auth_token(trimmed).is_ok() {
            return Some(trimmed.to_string());
        }
    }

    let path = credentials_path();
    let content = std::fs::read_to_string(&path).ok()?;
    let doc = parse_toml(&content, &path.display().to_string()).ok()?;
    let norm_url = url.trim().trim_end_matches('/');

    // 1. Check `[[registries]]` entries for exact or prefix match
    if let Some(entries) = doc.array_tables.get("registries") {
        for tbl in entries {
            if let (Some(u), Some(t)) = (
                tbl.get("url").and_then(|v| v.as_str()),
                tbl.get("token").and_then(|v| v.as_str()),
            ) {
                let u_norm = u.trim().trim_end_matches('/');
                if !u_norm.is_empty()
                    && (norm_url == u_norm || norm_url.starts_with(&format!("{}/", u_norm)))
                    && validate_auth_token(t).is_ok()
                {
                    return Some(t.trim().to_string());
                }
            }
        }
    }

    // 2. Check `[registries]` map entries
    if let Some(regs_tbl) = doc.tables.get("registries") {
        for (u, v) in regs_tbl {
            if let Some(t) = v.as_str() {
                let u_norm = u.trim().trim_end_matches('/');
                if !u_norm.is_empty()
                    && (norm_url == u_norm || norm_url.starts_with(&format!("{}/", u_norm)))
                    && validate_auth_token(t).is_ok()
                {
                    return Some(t.trim().to_string());
                }
            }
        }
    }

    // 3. Fallback to `[registry].token`
    if let Some(reg_tbl) = doc.tables.get("registry") {
        if let Some(t) = reg_tbl.get("token").and_then(|v| v.as_str()) {
            if validate_auth_token(t).is_ok() {
                return Some(t.trim().to_string());
            }
        }
    }

    None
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

/// A dependency requirement declared inside a sparse index version record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexDep {
    pub name: String,
    pub req: String,
    pub registry: Option<String>,
}

/// Sparse index record for a single package version.
#[derive(Debug, Clone)]
pub struct IndexVersionRecord {
    pub name: String,
    pub vers: String,
    pub cksum: String,
    pub deps: Vec<IndexDep>,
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

/// Validates a package name (`[A-Za-z0-9_-]+`, starting with an ASCII alphanumeric).
pub fn validate_package_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("package name cannot be empty".to_string());
    };
    if !first.is_ascii_alphanumeric() {
        return Err(format!(
            "invalid package name `{}`: must start with an ASCII alphanumeric character",
            name
        ));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(format!(
            "invalid package name `{}`: only ASCII alphanumerics, `_`, and `-` are allowed",
            name
        ));
    }
    Ok(())
}

fn validate_sha256_token(sha: &str) -> Result<&str, String> {
    let bare = sha.strip_prefix("sha256:").unwrap_or(sha);
    if bare.is_empty() || !bare.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid SHA-256 checksum `{}`", sha));
    }
    Ok(bare)
}

fn is_local_git_repo(path: &Path) -> bool {
    path.join(".git").exists() || (path.join("HEAD").is_file() && path.join("objects").is_dir())
}

/// Validates a Git dependency URL against an allowlist of `https://`, `ssh://`,
/// SCP-style `git@host:path`, or an existing local Git repository directory.
/// Rejects leading `-`, control characters, whitespace, and `ext::` helpers.
pub fn validate_git_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("git URL cannot be empty".to_string());
    }
    if url.starts_with('-') {
        return Err(format!(
            "invalid git URL `{}`: leading `-` is not allowed",
            url
        ));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "invalid git URL `{}`: control characters and whitespace are not allowed",
            url
        ));
    }
    if url.to_ascii_lowercase().contains("ext::") || url.contains("::") {
        return Err(format!(
            "invalid git URL `{}`: git remote helper syntax (`ext::`/`::`) is forbidden",
            url
        ));
    }
    if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("ssh://")) {
        let host = rest.split('/').next().unwrap_or("");
        if host.is_empty() || host.starts_with('-') {
            return Err(format!("invalid git URL `{}`: missing or invalid host", url));
        }
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("git@") {
        if let Some((host, path)) = rest.split_once(':') {
            if !host.is_empty()
                && !host.starts_with('-')
                && !host.contains('/')
                && !host.contains('@')
                && !path.is_empty()
                && !path.starts_with('-')
            {
                return Ok(());
            }
        }
        return Err(format!(
            "invalid SCP-style git URL `{}`: expected `git@host:path`",
            url
        ));
    }
    // Allow existing local Git repository directories (no URL scheme) for offline/local workflows.
    if !url.contains("://") && is_local_git_repo(Path::new(url)) {
        return Ok(());
    }
    Err(format!(
        "unsupported git URL `{}`: only `https://`, `ssh://`, and `git@host:path` are allowed",
        url
    ))
}

/// Validates a Git rev/tag/branch reference before passing it to `git checkout`.
pub fn validate_git_ref(git_ref: &str) -> Result<(), String> {
    if git_ref.is_empty() {
        return Err("git ref cannot be empty".to_string());
    }
    if git_ref.starts_with('-') {
        return Err(format!(
            "invalid git ref `{}`: leading `-` is not allowed",
            git_ref
        ));
    }
    if git_ref.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "invalid git ref `{}`: control characters and whitespace are not allowed",
            git_ref
        ));
    }
    if git_ref.contains("..") || git_ref.contains("@{") {
        return Err(format!(
            "invalid git ref `{}`: `..` and `@{{` sequences are not allowed",
            git_ref
        ));
    }
    Ok(())
}

/// Computes the standard Cargo-style sparse index relative path for `pkg_name` after validating it.
pub fn try_sparse_index_rel_path(pkg_name: &str) -> Result<String, String> {
    validate_package_name(pkg_name)?;
    let lower = pkg_name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    Ok(match bytes.len() {
        1 => format!("1/{}", lower),
        2 => format!("2/{}", lower),
        3 => format!("3/{}/{}", &lower[..1], lower),
        _ => format!("{}/{}/{}", &lower[..2], &lower[2..4], lower),
    })
}

/// Computes the standard Cargo-style sparse index relative path for `pkg_name`.
/// Panics if `pkg_name` fails `validate_package_name`.
pub fn sparse_index_rel_path(pkg_name: &str) -> String {
    try_sparse_index_rel_path(pkg_name).unwrap_or_else(|e| panic!("{}", e))
}

fn hardened_git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("core.symlinks=false");
    cmd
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
    fetch_git_dependency_with_pinned_rev(
        dep_name,
        url,
        rev,
        tag,
        branch,
        None,
        offline,
        manifest_file,
        span,
    )
}

/// Fetches a Git dependency into the local cache, honoring an optional `pinned_rev`
/// from `ichor.lock` when the manifest does not pin an explicit `rev`.
#[allow(clippy::too_many_arguments)]
pub fn fetch_git_dependency_with_pinned_rev(
    dep_name: &str,
    url: &str,
    rev: Option<&str>,
    tag: Option<&str>,
    branch: Option<&str>,
    pinned_rev: Option<&str>,
    offline: bool,
    manifest_file: &str,
    span: Span,
) -> Result<FetchedGit, Diagnostic> {
    validate_git_url(url).map_err(|e| {
        reg_err(
            manifest_file,
            format!("invalid git dependency `{}`: {}", dep_name, e),
            "use an `https://`, `ssh://`, or `git@host:path` Git URL without leading `-` or control characters",
            span,
        )
    })?;
    for r in [rev, tag, branch, pinned_rev].into_iter().flatten() {
        validate_git_ref(r).map_err(|e| {
            reg_err(
                manifest_file,
                format!("invalid git ref for dependency `{}`: {}", dep_name, e),
                "ensure `rev`, `tag`, and `branch` do not start with `-` or contain control characters",
                span,
            )
        })?;
    }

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

    let is_local_fs = !url.contains("://") && is_local_git_repo(Path::new(url));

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
        let clone_out = hardened_git_command()
            .arg("clone")
            .arg("--quiet")
            .arg("--")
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
        let already_has_pinned = pinned_rev.is_some_and(|pr| {
            hardened_git_command()
                .arg("-C")
                .arg(&repo_dir)
                .arg("cat-file")
                .arg("-e")
                .arg(format!("{}^{{commit}}", pr))
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        });
        if !already_has_pinned {
            let _ = hardened_git_command()
                .arg("-C")
                .arg(&repo_dir)
                .arg("fetch")
                .arg("--all")
                .arg("--tags")
                .arg("--quiet")
                .output();
        }
    }

    // Checkout explicit manifest rev, or locked pinned_rev, or manifest tag/branch.
    let target_ref = rev.or(pinned_rev).or(tag).or(branch);
    if let Some(git_ref) = target_ref {
        let co = hardened_git_command()
            .arg("-C")
            .arg(&repo_dir)
            .arg("checkout")
            .arg("--quiet")
            .arg("--end-of-options")
            .arg(git_ref)
            .arg("--")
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
            let co2 = hardened_git_command()
                .arg("-C")
                .arg(&repo_dir)
                .arg("checkout")
                .arg("--quiet")
                .arg("--end-of-options")
                .arg(format!("origin/{}", git_ref))
                .arg("--")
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

    let rev_out = hardened_git_command()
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

/// A version constraint input to the backtracking SemVer solver.
#[derive(Debug, Clone)]
pub struct RegistryConstraint {
    pub name: String,
    pub registry_url: String,
    pub req: VersionReq,
    pub req_str: String,
    pub requested_by: String,
}

/// Fetches and parses sparse index records for `dep_name` from `index_url` (or cache if `offline`).
pub fn fetch_registry_index_records(
    dep_name: &str,
    index_url: &str,
    offline: bool,
    manifest_file: &str,
    span: Span,
) -> Result<(IndexConfig, Vec<IndexVersionRecord>), Diagnostic> {
    validate_package_name(dep_name).map_err(|e| {
        reg_err(
            manifest_file,
            e,
            "package names must match `[A-Za-z0-9_-]+` and start with an ASCII alphanumeric",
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

        let sparse_rel = try_sparse_index_rel_path(dep_name).map_err(|e| {
            reg_err(
                manifest_file,
                e,
                "package names must match `[A-Za-z0-9_-]+` and start with an ASCII alphanumeric",
                span,
            )
        })?;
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
    Ok((index_cfg, records))
}

/// Backtracking SemVer solver that unifies overlapping version constraints across direct
/// and transitive sparse-registry dependencies.
///
/// Prefers locked `pinned` versions when compatible, otherwise highest compatible SemVer,
/// and backtracks if a transitive dependency introduces a conflict.
pub fn resolve_registry_versions<F>(
    roots: &[RegistryConstraint],
    pinned: &BTreeMap<(String, String), String>,
    fetch_index: &mut F,
) -> Result<BTreeMap<(String, String), IndexVersionRecord>, String>
where
    F: FnMut(&str, &str) -> Result<Vec<IndexVersionRecord>, String>,
{
    let mut index_cache: BTreeMap<(String, String), Vec<IndexVersionRecord>> = BTreeMap::new();
    let mut constraints: BTreeMap<(String, String), Vec<RegistryConstraint>> = BTreeMap::new();
    for c in roots {
        let key = (c.name.clone(), c.registry_url.trim_end_matches('/').to_string());
        constraints.entry(key).or_default().push(c.clone());
    }

    let mut selected: BTreeMap<(String, String), (Version, IndexVersionRecord)> = BTreeMap::new();
    let mut last_error: Option<String> = None;

    fn solve<F>(
        constraints: &mut BTreeMap<(String, String), Vec<RegistryConstraint>>,
        selected: &mut BTreeMap<(String, String), (Version, IndexVersionRecord)>,
        pinned: &BTreeMap<(String, String), String>,
        index_cache: &mut BTreeMap<(String, String), Vec<IndexVersionRecord>>,
        fetch_index: &mut F,
        last_error: &mut Option<String>,
    ) -> Result<bool, String>
    where
        F: FnMut(&str, &str) -> Result<Vec<IndexVersionRecord>, String>,
    {
        // Pick the next unresolved package in deterministic order.
        let next_key = constraints
            .keys()
            .find(|k| !selected.contains_key(*k))
            .cloned();
        let Some(key) = next_key else {
            return Ok(true);
        };

        if !index_cache.contains_key(&key) {
            let recs = fetch_index(&key.0, &key.1)?;
            index_cache.insert(key.clone(), recs);
        }
        let records = index_cache.get(&key).cloned().unwrap_or_default();
        let active_constraints = constraints.get(&key).cloned().unwrap_or_default();

        // Collect all non-yanked versions that satisfy every active constraint on `key`.
        let mut candidates: Vec<(Version, IndexVersionRecord)> = Vec::new();
        for rec in records {
            if rec.yanked {
                continue;
            }
            if let Ok(ver) = Version::parse(&rec.vers) {
                if active_constraints.iter().all(|c| c.req.matches(&ver)) {
                    candidates.push((ver, rec));
                }
            }
        }
        // Sort descending (highest SemVer first).
        candidates.sort_by(|a, b| b.0.cmp(&a.0));

        // If a locked pinned version is in candidates, prefer it first.
        if let Some(pin_ver) = pinned.get(&key) {
            if let Some(pos) = candidates.iter().position(|(_, r)| r.vers == *pin_ver) {
                let pinned_item = candidates.remove(pos);
                candidates.insert(0, pinned_item);
            }
        }

        if candidates.is_empty() {
            let req_desc: Vec<String> = active_constraints
                .iter()
                .map(|c| format!("`{}` (from `{}`)", c.req_str, c.requested_by))
                .collect();
            *last_error = Some(format!(
                "no version of `{}` in registry `{}` satisfies constraints: {}",
                key.0,
                key.1,
                req_desc.join(", ")
            ));
            return Ok(false);
        }

        for (ver, rec) in candidates {
            // Check compatibility of `rec.deps` with already-selected packages.
            let mut dep_constraints: Vec<((String, String), RegistryConstraint)> = Vec::new();
            let mut compatible = true;
            for dep in &rec.deps {
                let dep_req = match VersionReq::parse(&dep.req) {
                    Ok(r) => r,
                    Err(e) => {
                        *last_error = Some(format!(
                            "invalid SemVer constraint `{}` for transitive dependency `{}` of `{}` v{}: {}",
                            dep.req, dep.name, key.0, rec.vers, e
                        ));
                        compatible = false;
                        break;
                    }
                };
                let dep_reg = dep
                    .registry
                    .as_deref()
                    .unwrap_or(&key.1)
                    .trim_end_matches('/')
                    .to_string();
                let dep_key = (dep.name.clone(), dep_reg.clone());
                if let Some((already_ver, _)) = selected.get(&dep_key) {
                    if !dep_req.matches(already_ver) {
                        *last_error = Some(format!(
                            "version conflict for `{}`: `{}` v{} requires `{}`, but `{}` is already selected",
                            dep.name, key.0, rec.vers, dep.req, already_ver
                        ));
                        compatible = false;
                        break;
                    }
                }
                dep_constraints.push((
                    dep_key,
                    RegistryConstraint {
                        name: dep.name.clone(),
                        registry_url: dep_reg,
                        req: dep_req,
                        req_str: dep.req.clone(),
                        requested_by: format!("{}@{}", key.0, rec.vers),
                    },
                ));
            }
            if !compatible {
                continue;
            }

            // Tentatively select `(ver, rec)` and push its dependency constraints.
            selected.insert(key.clone(), (ver, rec));
            for (dk, dc) in &dep_constraints {
                constraints.entry(dk.clone()).or_default().push(dc.clone());
            }

            if solve(
                constraints,
                selected,
                pinned,
                index_cache,
                fetch_index,
                last_error,
            )? {
                return Ok(true);
            }

            // Backtrack: remove tentative constraints and selection.
            for (dk, _) in &dep_constraints {
                if let Some(list) = constraints.get_mut(dk) {
                    list.pop();
                    if list.is_empty() {
                        constraints.remove(dk);
                    }
                }
            }
            selected.remove(&key);
        }

        Ok(false)
    }

    let solved = solve(
        &mut constraints,
        &mut selected,
        pinned,
        &mut index_cache,
        fetch_index,
        &mut last_error,
    )?;
    if solved {
        Ok(selected
            .into_iter()
            .map(|(k, (_, rec))| (k, rec))
            .collect())
    } else {
        Err(last_error.unwrap_or_else(|| "failed to resolve compatible registry versions".into()))
    }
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
    validate_package_name(dep_name).map_err(|e| {
        reg_err(
            manifest_file,
            e,
            "package names must match `[A-Za-z0-9_-]+` and start with an ASCII alphanumeric",
            span,
        )
    })?;
    if let Some(pv) = pinned_version {
        Version::parse(pv).map_err(|e| {
            reg_err(
                manifest_file,
                format!("invalid pinned version `{}` for dependency `{}`: {}", pv, dep_name, e),
                "check `ichor.lock` for corrupted version strings",
                span,
            )
        })?;
    }
    if let Some(exp_sha) = expected_sha256 {
        validate_sha256_token(exp_sha).map_err(|e| {
            reg_err(
                manifest_file,
                format!("invalid pinned checksum for dependency `{}`: {}", dep_name, e),
                "check `ichor.lock` for corrupted SHA-256 digests",
                span,
            )
        })?;
    }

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

        let sparse_rel = try_sparse_index_rel_path(dep_name).map_err(|e| {
            reg_err(
                manifest_file,
                e,
                "package names must match `[A-Za-z0-9_-]+` and start with an ASCII alphanumeric",
                span,
            )
        })?;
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

    validate_package_name(&record.name).map_err(|e| {
        reg_err(
            manifest_file,
            format!("invalid package name in registry index: {}", e),
            "verify the registry index record contains a valid package name",
            span,
        )
    })?;
    Version::parse(&record.vers).map_err(|e| {
        reg_err(
            manifest_file,
            format!("invalid version `{}` in registry index for `{}`: {}", record.vers, dep_name, e),
            "verify the registry index record contains a valid SemVer version",
            span,
        )
    })?;
    let expected_hex = validate_sha256_token(&record.cksum).map_err(|e| {
        reg_err(
            manifest_file,
            format!("invalid checksum in registry index for `{}` v{}: {}", dep_name, record.vers, e),
            "verify the registry index record contains a valid SHA-256 hex digest",
            span,
        )
    })?;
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
        let dl_url = resolve_download_url(base_url, &index_cfg, record).map_err(|e| {
            reg_err(
                manifest_file,
                format!(
                    "rejected unsafe download URL for `{}` v{}: {}",
                    dep_name, record.vers, e
                ),
                "remote `https://` registries may only download from `https://` URLs",
                span,
            )
        })?;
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
) -> Result<String, String> {
    let resolved = if let Some(direct) = &rec.dl {
        if direct.contains("://") {
            direct.clone()
        } else {
            format!("{}/{}", base_url, direct.trim_start_matches('/'))
        }
    } else if let Some(dl_tmpl) = &cfg.dl {
        if dl_tmpl.contains("{crate}") || dl_tmpl.contains("{version}") {
            dl_tmpl
                .replace("{crate}", &rec.name)
                .replace("{version}", &rec.vers)
        } else {
            format!(
                "{}/{}/{}/download",
                dl_tmpl.trim_end_matches('/'),
                rec.name,
                rec.vers
            )
        }
    } else {
        format!("{}/dl/{}/{}.tar.gz", base_url, rec.name, rec.vers)
    };

    if resolved.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "download URL `{}` contains forbidden control or whitespace characters",
            resolved
        ));
    }

    if base_url.starts_with("https://") {
        if !resolved.starts_with("https://") {
            return Err(format!(
                "refusing scheme downgrade/redirect from `https://` registry to `{}`",
                resolved
            ));
        }
        return Ok(resolved);
    }
    if base_url.starts_with("http://") {
        if !resolved.starts_with("http://") && !resolved.starts_with("https://") {
            return Err(format!(
                "refusing redirect from `http://` registry to non-HTTP URL `{}`",
                resolved
            ));
        }
        return Ok(resolved);
    }
    if base_url.starts_with("file://") {
        if !resolved.starts_with("file://") && !resolved.starts_with("https://") {
            return Err(format!(
                "unsupported download URL `{}` for `file://` registry",
                resolved
            ));
        }
        return Ok(resolved);
    }

    Err(format!("unsupported registry base URL scheme `{}`", base_url))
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
    unpack_tar_archive_with_limits(
        archive_path,
        extract_dir,
        dep_name,
        manifest_file,
        span,
        MAX_UNPACK_BYTES,
        MAX_UNPACK_ENTRIES,
    )
}

fn sanitize_tar_entry_path(raw_bytes: &[u8], path: &Path) -> Result<PathBuf, String> {
    if raw_bytes.is_empty() {
        return Err("archive entry has an empty path".to_string());
    }
    if raw_bytes.contains(&0) {
        return Err("archive entry path contains NUL byte".to_string());
    }
    if raw_bytes.contains(&b'\\') {
        return Err(format!(
            "archive entry `{}` contains forbidden backslash `\\`",
            path.display()
        ));
    }
    if raw_bytes.starts_with(b"/") {
        return Err(format!(
            "archive entry `{}` uses an absolute path",
            path.display()
        ));
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => clean.push(seg),
            Component::ParentDir => {
                return Err(format!(
                    "archive entry `{}` contains forbidden `..` path traversal segment",
                    path.display()
                ));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "archive entry `{}` uses an absolute or prefixed path",
                    path.display()
                ));
            }
        }
    }
    Ok(clean)
}

fn extract_tar_stream<R: Read>(
    reader: R,
    tmp_dir: &Path,
    max_bytes: u64,
    max_entries: usize,
) -> Result<(), String> {
    // Bound the total decompressed tar stream to stop decompression bombs before header scanning.
    let stream_limit = max_bytes.saturating_add((max_entries as u64 + 4).saturating_mul(2048));
    let limited_reader = reader.take(stream_limit);
    let mut archive = Archive::new(limited_reader);
    let entries = archive
        .entries()
        .map_err(|e| format!("failed to read tar archive entries: {}", e))?;

    let mut entry_count: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut buf = [0u8; 16 * 1024];

    for entry_res in entries {
        entry_count += 1;
        if entry_count > max_entries {
            return Err(format!(
                "archive exceeds maximum entry count limit ({} entries)",
                max_entries
            ));
        }

        let mut entry = entry_res.map_err(|e| format!("invalid tar entry: {}", e))?;
        let entry_type = entry.header().entry_type();
        let mode = entry.header().mode().unwrap_or(0);
        let declared_size = entry.header().size().unwrap_or(0);

        if (mode & 0o6000) != 0 {
            return Err(format!(
                "archive entry has forbidden setuid/setgid mode bits (0o{:o})",
                mode
            ));
        }

        match entry_type {
            EntryType::Symlink => {
                return Err("archive contains forbidden symlink entry".to_string());
            }
            EntryType::Link => {
                return Err("archive contains forbidden hardlink entry".to_string());
            }
            EntryType::Char | EntryType::Block => {
                return Err("archive contains forbidden device node entry".to_string());
            }
            EntryType::Fifo => {
                return Err("archive contains forbidden FIFO entry".to_string());
            }
            EntryType::Directory | EntryType::Regular => {}
            other => {
                return Err(format!(
                    "archive contains unsupported entry type `{:?}`",
                    other
                ));
            }
        }

        let raw_bytes = entry.path_bytes().into_owned();
        let path = entry
            .path()
            .map_err(|e| format!("invalid archive entry path: {}", e))?
            .into_owned();
        let clean_rel = sanitize_tar_entry_path(&raw_bytes, &path)?;

        if clean_rel.as_os_str().is_empty() {
            if entry_type == EntryType::Directory {
                continue;
            }
            return Err(format!(
                "archive regular file entry `{}` resolves to an empty path",
                path.display()
            ));
        }

        let dest = tmp_dir.join(&clean_rel);
        match entry_type {
            EntryType::Directory => {
                std::fs::create_dir_all(&dest)
                    .map_err(|e| format!("failed to create directory `{}`: {}", dest.display(), e))?;
            }
            EntryType::Regular => {
                if total_bytes.saturating_add(declared_size) > max_bytes {
                    return Err(format!(
                        "archive exceeds maximum uncompressed size limit ({} bytes)",
                        max_bytes
                    ));
                }
                if let Some(parent) = dest.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| {
                        format!("failed to create parent directory `{}`: {}", parent.display(), e)
                    })?;
                }
                let mut out_file = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&dest)
                    .map_err(|e| format!("failed to create file `{}`: {}", dest.display(), e))?;
                loop {
                    let n = entry
                        .read(&mut buf)
                        .map_err(|e| format!("failed to read archive entry `{}`: {}", path.display(), e))?;
                    if n == 0 {
                        break;
                    }
                    total_bytes = total_bytes.saturating_add(n as u64);
                    if total_bytes > max_bytes {
                        return Err(format!(
                            "archive exceeds maximum uncompressed size limit ({} bytes)",
                            max_bytes
                        ));
                    }
                    out_file
                        .write_all(&buf[..n])
                        .map_err(|e| format!("failed to write file `{}`: {}", dest.display(), e))?;
                }
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let safe_mode = if (mode & 0o111) != 0 {
                        (mode & 0o0777) | 0o600
                    } else {
                        0o644
                    };
                    let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(safe_mode));
                }
            }
            _ => unreachable!(),
        }
    }

    Ok(())
}

fn unpack_tar_archive_with_limits(
    archive_path: &Path,
    extract_dir: &Path,
    dep_name: &str,
    manifest_file: &str,
    span: Span,
    max_bytes: u64,
    max_entries: usize,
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

    let mut probe = [0u8; 2];
    let is_gzip = File::open(archive_path)
        .and_then(|mut f| f.read_exact(&mut probe))
        .map(|_| probe == [0x1f, 0x8b])
        .unwrap_or(false);

    let file = File::open(archive_path).map_err(|e| {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        reg_err(
            manifest_file,
            format!("failed to open archive `{}` for `{}`: {}", archive_path.display(), dep_name, e),
            "verify the downloaded archive exists and is readable",
            span,
        )
    })?;

    let unpack_res = if is_gzip {
        let gz = GzDecoder::new(file);
        extract_tar_stream(gz, &tmp_dir, max_bytes, max_entries)
    } else {
        extract_tar_stream(file, &tmp_dir, max_bytes, max_entries)
    };

    if let Err(err_msg) = unpack_res {
        let _ = std::fs::remove_dir_all(&tmp_dir);
        return Err(reg_err(
            manifest_file,
            format!("failed to unpack archive for `{}`: {}", dep_name, err_msg),
            "verify the registry serves a valid, safe `.tar.gz` or `.tar` package archive",
            span,
        ));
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
        let _ = std::fs::remove_dir_all(&tmp_dir);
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

fn env_allow_insecure_http() -> bool {
    std::env::var("ICHOR_ALLOW_INSECURE_HTTP")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let host_port = rest.split('/').next().unwrap_or("");
    if host_port.is_empty() {
        return false;
    }
    let host = if let Some(after_bracket) = host_port.strip_prefix('[') {
        match after_bracket.split_once(']') {
            Some((ipv6, _)) => ipv6,
            None => return false,
        }
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Ok(ip4) = host.parse::<Ipv4Addr>() {
        return ip4.is_loopback();
    }
    if let Ok(ip6) = host.parse::<Ipv6Addr>() {
        return ip6.is_loopback();
    }
    false
}

/// Publishes a package to a `file://` local sparse registry, HTTPS/loopback-HTTP sparse registry, or dry-run output.
pub fn publish_to_registry(
    manifest: &Manifest,
    registry_url: Option<&str>,
    dry_run: bool,
    out_dir: Option<&Path>,
) -> Result<String, Diagnostic> {
    publish_to_registry_with_http_policy(
        manifest,
        registry_url,
        dry_run,
        out_dir,
        env_allow_insecure_http(),
    )
}

/// Publishes a package to a sparse registry with explicit control over allowing insecure non-loopback HTTP.
pub fn publish_to_registry_with_http_policy(
    manifest: &Manifest,
    registry_url: Option<&str>,
    dry_run: bool,
    out_dir: Option<&Path>,
    allow_insecure_http: bool,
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

    validate_package_name(&pkg.name).map_err(|e| {
        reg_err(
            &file_str,
            e,
            "package names must match `[A-Za-z0-9_-]+` and start with an ASCII alphanumeric",
            Span::dummy(),
        )
    })?;
    Version::parse(&pkg.version).map_err(|e| {
        reg_err(
            &file_str,
            format!("invalid package version `{}`: {}", pkg.version, e),
            "use a valid SemVer version such as `0.1.0` in `[package].version`",
            Span::dummy(),
        )
    })?;

    let mut non_registry_deps: Vec<String> = Vec::new();
    for (dep_name, dep_spec) in &manifest.dependencies {
        match &dep_spec.source {
            DependencySource::Registry { .. } => {}
            DependencySource::Path(p) => {
                non_registry_deps.push(format!("`{}` (path = `{}`)", dep_name, p.display()));
            }
            DependencySource::Git { url, .. } => {
                non_registry_deps.push(format!("`{}` (git = `{}`)", dep_name, url));
            }
        }
    }
    if !non_registry_deps.is_empty() {
        return Err(reg_err(
            &file_str,
            format!(
                "cannot publish `{}` v{} with non-registry dependencies: {}",
                pkg.name,
                pkg.version,
                non_registry_deps.join(", ")
            ),
            "replace `path` and `git` entries in `[dependencies]` with published registry version requirements before publishing",
            Span::dummy(),
        ));
    }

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

    let mut deps_json: Vec<String> = Vec::new();
    for (dep_name, dep_spec) in &manifest.dependencies {
        if let DependencySource::Registry {
            version_req,
            registry,
        } = &dep_spec.source
        {
            if let Some(reg) = registry {
                deps_json.push(format!(
                    "{{\"name\":\"{}\",\"req\":\"{}\",\"registry\":\"{}\"}}",
                    escape_json(dep_name),
                    escape_json(version_req),
                    escape_json(reg),
                ));
            } else {
                deps_json.push(format!(
                    "{{\"name\":\"{}\",\"req\":\"{}\"}}",
                    escape_json(dep_name),
                    escape_json(version_req),
                ));
            }
        }
    }

    let index_line = format!(
        "{{\"name\":\"{}\",\"vers\":\"{}\",\"cksum\":\"{}\",\"deps\":[{}],\"caps\":[{}],\"test_caps\":[{}],\"yanked\":false}}",
        escape_json(&pkg.name),
        escape_json(&pkg.version),
        sha,
        deps_json.join(","),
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
        let rel_idx = try_sparse_index_rel_path(&pkg.name).map_err(|e| {
            reg_err(
                &file_str,
                e,
                "package names must match `[A-Za-z0-9_-]+` and start with an ASCII alphanumeric",
                Span::dummy(),
            )
        })?;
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

    let bearer_token = load_registry_token(reg_url);

    if reg_url.starts_with("https://") {
        let publish_url = format!(
            "{}/api/v1/packages/{}/{}/publish",
            reg_url.trim_end_matches('/'),
            pkg.name,
            pkg.version
        );
        https_put_bytes(&publish_url, &bytes, &index_line, bearer_token.as_deref()).map_err(|e| {
            reg_err(
                &file_str,
                format!(
                    "failed to publish `{}` v{} to `{}`: {}",
                    pkg.name, pkg.version, publish_url, e
                ),
                "verify the HTTPS registry server accepts `PUT /api/v1/packages/<name>/<ver>/publish` or use `--dry-run`",
                Span::dummy(),
            )
        })?;
        return Ok(format!(
            "Published `{}` v{} to `{}`\n  sha256: sha256:{}\n",
            pkg.name, pkg.version, reg_url, sha
        ));
    }

    if reg_url.starts_with("http://") {
        if !allow_insecure_http && !is_loopback_http_url(reg_url) {
            return Err(reg_err(
                &file_str,
                format!(
                    "refusing to publish `{}` v{} over plaintext HTTP to non-loopback registry `{}`",
                    pkg.name, pkg.version, reg_url
                ),
                "use an `https://` registry URL (or set `ICHOR_ALLOW_INSECURE_HTTP=1` for local testing)",
                Span::dummy(),
            ));
        }
        let publish_url = format!(
            "{}/api/v1/packages/{}/{}/publish",
            reg_url.trim_end_matches('/'),
            pkg.name,
            pkg.version
        );
        let http_token = if allow_insecure_http {
            bearer_token.as_deref()
        } else {
            None
        };
        http_put_bytes(&publish_url, &bytes, &index_line, http_token).map_err(|e| {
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
        "use `https://...`, `file://...`, or `--dry-run`",
        Span::dummy(),
    ))
}

/// Fetches raw bytes from `file://`, `http://`, or `https://` (via hardened `curl`).
/// Automatically attaches `Authorization: Bearer <token>` over HTTPS when credentials are configured.
pub fn fetch_url_bytes(url: &str) -> Result<Vec<u8>, String> {
    let token = load_registry_token(url);
    fetch_url_bytes_with_auth(url, token.as_deref(), env_allow_insecure_http())
}

static TEMP_BODY_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Escapes a header value for inclusion inside double quotes in a `curl -K -` config stream.
/// Rejects CR, LF, and any control characters to prevent config directive or header injection.
fn escape_curl_config_value(val: &str) -> Result<String, String> {
    if val.chars().any(|c| c == '\r' || c == '\n' || c.is_control()) {
        return Err(
            "curl config header value contains forbidden control or CRLF characters".to_string(),
        );
    }
    let mut out = String::with_capacity(val.len());
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Formats a validated `Authorization: Bearer <token>` header directive for `curl -K -` stdin.
fn format_curl_auth_config(token: &str) -> Result<String, String> {
    let clean = validate_auth_token(token)?;
    let escaped = escape_curl_config_value(clean)?;
    Ok(format!("header = \"Authorization: Bearer {}\"\n", escaped))
}

/// RAII temporary file for HTTPS PUT request bodies (created with `0o600` on Unix and
/// guaranteed to be unlinked on drop, including error and panic paths).
struct TempBodyFile {
    path: PathBuf,
}

impl TempBodyFile {
    fn create(body: &[u8]) -> Result<Self, String> {
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        let mut last_err: Option<std::io::Error> = None;
        for _ in 0..64 {
            let seq = TEMP_BODY_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("ichor_put_body_{}_{}.bin", pid, seq));
            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&path) {
                Ok(mut file) => {
                    let guard = Self { path };
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.set_permissions(std::fs::Permissions::from_mode(0o600))
                            .map_err(|e| {
                                format!(
                                    "failed to set 0600 permissions on temporary request body file `{}`: {}",
                                    guard.path.display(),
                                    e
                                )
                            })?;
                    }
                    file.write_all(body).map_err(|e| {
                        format!(
                            "failed to write temporary request body file `{}`: {}",
                            guard.path.display(),
                            e
                        )
                    })?;
                    file.flush().map_err(|e| {
                        format!(
                            "failed to flush temporary request body file `{}`: {}",
                            guard.path.display(),
                            e
                        )
                    })?;
                    return Ok(guard);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    last_err = Some(e);
                    continue;
                }
                Err(e) => {
                    return Err(format!(
                        "failed to create temporary request body file `{}`: {}",
                        path.display(),
                        e
                    ));
                }
            }
        }
        Err(format!(
            "failed to allocate unique temporary request body file in `{}`: {}",
            dir.display(),
            last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "exhausted retries".to_string())
        ))
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempBodyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn run_curl_with_optional_config(
    mut cmd: Command,
    curl_config: Option<&str>,
    context: &str,
    bearer_token: Option<&str>,
) -> Result<std::process::Output, String> {
    if let Some(config) = curl_config {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| redact_token(&format!("failed to invoke `curl` {}: {}", context, e), bearer_token))?;
        let mut write_err: Option<std::io::Error> = None;
        if let Some(mut stdin) = child.stdin.take() {
            if let Err(e) = stdin.write_all(config.as_bytes()) {
                if e.kind() != std::io::ErrorKind::BrokenPipe {
                    write_err = Some(e);
                }
            }
        }
        let out = child.wait_with_output().map_err(|e| {
            redact_token(
                &format!("failed waiting for `curl` {}: {}", context, e),
                bearer_token,
            )
        })?;
        if let Some(e) = write_err {
            return Err(redact_token(
                &format!("failed to write auth config to `curl` stdin {}: {}", context, e),
                bearer_token,
            ));
        }
        Ok(out)
    } else {
        cmd.stdin(Stdio::null())
            .output()
            .map_err(|e| redact_token(&format!("failed to invoke `curl` {}: {}", context, e), bearer_token))
    }
}

/// Fetches raw bytes from `file://`, `http://`, or `https://` with explicit Bearer token and HTTP auth policy.
/// By default (`allow_insecure_http = false`), Bearer tokens are ONLY sent over `https://`.
pub fn fetch_url_bytes_with_auth(
    url: &str,
    bearer_token: Option<&str>,
    allow_insecure_http: bool,
) -> Result<Vec<u8>, String> {
    fetch_url_bytes_with_auth_via_curl(url, bearer_token, allow_insecure_http, OsStr::new("curl"))
}

fn fetch_url_bytes_with_auth_via_curl(
    url: &str,
    bearer_token: Option<&str>,
    allow_insecure_http: bool,
    curl_bin: &OsStr,
) -> Result<Vec<u8>, String> {
    if url.chars().any(|c| c.is_control()) {
        return Err(format!("URL `{}` contains forbidden control characters", url));
    }
    let clean_token = match bearer_token {
        Some(tok) => Some(validate_auth_token(tok)?),
        None => None,
    };
    if let Some(path) = url.strip_prefix("file://") {
        return std::fs::read(path)
            .map_err(|e| format!("failed to read `{}`: {}", path, e));
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let http_token = if allow_insecure_http {
            clean_token
        } else {
            None
        };
        return http_get_bytes(rest, http_token);
    }
    if url.starts_with("https://") {
        let curl_config = match clean_token {
            Some(tok) => Some(format_curl_auth_config(tok)?),
            None => None,
        };
        let mut cmd = Command::new(curl_bin);
        cmd.arg("-fsSL")
            .arg("--proto")
            .arg("=https")
            .arg("--proto-redir")
            .arg("=https")
            .arg("--max-filesize")
            .arg(CURL_MAX_FILESIZE_BYTES)
            .arg("--connect-timeout")
            .arg(CURL_CONNECT_TIMEOUT_SECS)
            .arg("--max-time")
            .arg(CURL_MAX_TIME_SECS);
        if curl_config.is_some() {
            cmd.arg("-K").arg("-");
        }
        cmd.arg("--").arg(url);
        let out = run_curl_with_optional_config(
            cmd,
            curl_config.as_deref(),
            &format!("for `{}`", url),
            clean_token,
        )?;
        if !out.status.success() {
            let err_text = String::from_utf8_lossy(&out.stderr);
            return Err(redact_token(
                &format!("curl failed for `{}`: {}", url, err_text.trim()),
                clean_token,
            ));
        }
        if out.stdout.len() > MAX_HTTP_RESPONSE_BYTES {
            return Err(format!(
                "HTTPS response from `{}` exceeded maximum size limit of {} bytes",
                url, MAX_HTTP_RESPONSE_BYTES
            ));
        }
        return Ok(out.stdout);
    }
    Err(format!("unsupported URL scheme `{}`", url))
}

fn https_put_bytes(
    url: &str,
    body: &[u8],
    metadata_header: &str,
    bearer_token: Option<&str>,
) -> Result<Vec<u8>, String> {
    https_put_bytes_via_curl(url, body, metadata_header, bearer_token, OsStr::new("curl"))
}

fn https_put_bytes_via_curl(
    url: &str,
    body: &[u8],
    metadata_header: &str,
    bearer_token: Option<&str>,
    curl_bin: &OsStr,
) -> Result<Vec<u8>, String> {
    if !url.starts_with("https://") {
        return Err(format!("expected https:// URL, got `{}`", url));
    }
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "HTTPS publish URL `{}` contains forbidden control or whitespace characters",
            url
        ));
    }
    if metadata_header.chars().any(|c| c == '\r' || c == '\n' || c.is_control()) {
        return Err("HTTP metadata header contains forbidden control/CRLF characters".to_string());
    }
    let clean_token = match bearer_token {
        Some(tok) => Some(validate_auth_token(tok)?),
        None => None,
    };
    let curl_config = match clean_token {
        Some(tok) => Some(format_curl_auth_config(tok)?),
        None => None,
    };

    let temp_body = TempBodyFile::create(body)?;
    let mut data_arg = OsString::from("@");
    data_arg.push(temp_body.path().as_os_str());

    let mut cmd = Command::new(curl_bin);
    cmd.arg("-fsS")
        .arg("-X")
        .arg("PUT")
        .arg("--proto")
        .arg("=https")
        .arg("--proto-redir")
        .arg("=https")
        .arg("--max-filesize")
        .arg(CURL_MAX_FILESIZE_BYTES)
        .arg("--connect-timeout")
        .arg(CURL_CONNECT_TIMEOUT_SECS)
        .arg("--max-time")
        .arg(CURL_MAX_TIME_SECS)
        .arg("-H")
        .arg("Content-Type: application/gzip")
        .arg("-H")
        .arg(format!("X-Ichor-Metadata: {}", metadata_header));
    if curl_config.is_some() {
        cmd.arg("-K").arg("-");
    }
    cmd.arg("--data-binary")
        .arg(&data_arg)
        .arg("--")
        .arg(url);

    let out = run_curl_with_optional_config(
        cmd,
        curl_config.as_deref(),
        &format!("for HTTPS PUT `{}`", url),
        clean_token,
    )?;
    if !out.status.success() {
        let err_text = String::from_utf8_lossy(&out.stderr);
        return Err(redact_token(
            &format!("curl HTTPS PUT failed for `{}`: {}", url, err_text.trim()),
            clean_token,
        ));
    }
    if out.stdout.len() > MAX_HTTP_RESPONSE_BYTES {
        return Err(format!(
            "HTTPS PUT response from `{}` exceeded maximum size limit of {} bytes",
            url, MAX_HTTP_RESPONSE_BYTES
        ));
    }
    Ok(out.stdout)
}

fn parse_http_host_path(rest: &str) -> Result<(&str, String, &str), String> {
    if rest.chars().any(|c| c == '\r' || c == '\n' || c.is_control() || c.is_whitespace()) {
        return Err("HTTP URL contains forbidden control, CRLF, or whitespace characters".to_string());
    }
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_port.is_empty() {
        return Err("HTTP URL is missing host".to_string());
    }
    let has_port = if host_port.starts_with('[') {
        host_port.contains("]:")
    } else {
        host_port.contains(':')
    };
    let addr = if has_port {
        host_port.to_string()
    } else {
        format!("{}:80", host_port)
    };
    Ok((host_port, addr, path))
}

fn connect_http_stream(addr: &str) -> Result<TcpStream, String> {
    let mut addrs = addr
        .to_socket_addrs()
        .map_err(|e| format!("failed to resolve `{}`: {}", addr, e))?;
    let sock_addr = addrs
        .next()
        .ok_or_else(|| format!("no socket address resolved for `{}`", addr))?;
    let stream = TcpStream::connect_timeout(&sock_addr, HTTP_CONNECT_TIMEOUT)
        .map_err(|e| format!("failed to connect to `{}`: {}", addr, e))?;
    stream
        .set_read_timeout(Some(HTTP_IO_TIMEOUT))
        .map_err(|e| format!("failed to set socket read timeout: {}", e))?;
    stream
        .set_write_timeout(Some(HTTP_IO_TIMEOUT))
        .map_err(|e| format!("failed to set socket write timeout: {}", e))?;
    Ok(stream)
}

fn read_http_response_capped(stream: &mut TcpStream, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut raw = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);
    stream
        .take(limit)
        .read_to_end(&mut raw)
        .map_err(|e| format!("failed to read HTTP response: {}", e))?;
    if raw.len() > max_bytes {
        return Err(format!(
            "HTTP response exceeded maximum size limit of {} bytes",
            max_bytes
        ));
    }
    parse_http_response(&raw)
}

fn http_get_bytes(rest: &str, bearer_token: Option<&str>) -> Result<Vec<u8>, String> {
    http_get_bytes_capped(rest, MAX_HTTP_RESPONSE_BYTES, bearer_token)
}

fn http_get_bytes_capped(
    rest: &str,
    max_bytes: usize,
    bearer_token: Option<&str>,
) -> Result<Vec<u8>, String> {
    let (host_header, addr, path) = parse_http_host_path(rest)?;
    if let Some(tok) = bearer_token {
        validate_auth_token(tok)?;
    }
    let mut stream = connect_http_stream(&addr)?;
    let auth_line = match bearer_token {
        Some(tok) => format!("Authorization: Bearer {}\r\n", tok),
        None => String::new(),
    };
    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ichor-pkg/0.1.0\r\n{}Connection: close\r\n\r\n",
        path, host_header, auth_line
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| redact_token(&format!("failed to write HTTP request: {}", e), bearer_token))?;
    read_http_response_capped(&mut stream, max_bytes).map_err(|e| redact_token(&e, bearer_token))
}

fn http_put_bytes(
    url: &str,
    body: &[u8],
    metadata_header: &str,
    bearer_token: Option<&str>,
) -> Result<Vec<u8>, String> {
    http_put_bytes_capped(url, body, metadata_header, MAX_HTTP_RESPONSE_BYTES, bearer_token)
}

fn http_put_bytes_capped(
    url: &str,
    body: &[u8],
    metadata_header: &str,
    max_bytes: usize,
    bearer_token: Option<&str>,
) -> Result<Vec<u8>, String> {
    if metadata_header
        .chars()
        .any(|c| c == '\r' || c == '\n' || c.is_control())
    {
        return Err("HTTP metadata header contains forbidden control or CRLF characters".to_string());
    }
    if let Some(tok) = bearer_token {
        validate_auth_token(tok)?;
    }
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("expected http:// URL, got `{}`", url))?;
    let (host_header, addr, path) = parse_http_host_path(rest)?;
    let mut stream = connect_http_stream(&addr)?;
    let auth_line = match bearer_token {
        Some(tok) => format!("Authorization: Bearer {}\r\n", tok),
        None => String::new(),
    };
    let header = format!(
        "PUT {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: ichor-pkg/0.1.0\r\nContent-Type: application/gzip\r\nX-Ichor-Metadata: {}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
        path,
        host_header,
        metadata_header,
        auth_line,
        body.len()
    );
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body))
        .map_err(|e| redact_token(&format!("failed to send HTTP PUT request: {}", e), bearer_token))?;
    read_http_response_capped(&mut stream, max_bytes).map_err(|e| redact_token(&e, bearer_token))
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
    let mut deps = Vec::new();
    if let Some(JsonVal::Array(dep_items)) = map.get("deps") {
        for item in dep_items {
            if let JsonVal::Object(dmap) = item {
                let Some(dname) = dmap.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                let dreq = dmap
                    .get("req")
                    .or_else(|| dmap.get("version_req"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("*");
                let dreg = dmap
                    .get("registry")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                deps.push(IndexDep {
                    name: dname.to_string(),
                    req: dreq.to_string(),
                    registry: dreg,
                });
            }
        }
    }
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
        deps,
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

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    static SEC_TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let n = SEC_TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ichor_manifest_sec_{}_{}_{}",
            label,
            std::process::id(),
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Writes a raw 512-byte USTAR tar header + padded payload (bypassing tar::Builder path checks
    /// so tests can construct malicious `../escape`, `/etc/passwd`, symlinks, hardlinks, setuid, etc.).
    fn append_raw_tar_entry(
        out: &mut Vec<u8>,
        name: &str,
        mode: u32,
        typeflag: u8,
        linkname: &str,
        data: &[u8],
    ) {
        let mut header = [0u8; 512];
        let name_bytes = name.as_bytes();
        header[..name_bytes.len().min(100)].copy_from_slice(&name_bytes[..name_bytes.len().min(100)]);
        write!(&mut header[100..108], "{:07o}\0", mode).unwrap();
        write!(&mut header[108..116], "{:07o}\0", 0u32).unwrap();
        write!(&mut header[116..124], "{:07o}\0", 0u32).unwrap();
        write!(&mut header[124..136], "{:011o}\0", data.len()).unwrap();
        write!(&mut header[136..148], "{:011o}\0", 0u64).unwrap();
        header[148..156].fill(b' ');
        header[156] = typeflag;
        let link_bytes = linkname.as_bytes();
        header[157..157 + link_bytes.len().min(100)]
            .copy_from_slice(&link_bytes[..link_bytes.len().min(100)]);
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");

        let chksum: u32 = header.iter().map(|&b| b as u32).sum();
        write!(&mut header[148..156], "{:06o}\0 ", chksum).unwrap();

        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            out.extend(std::iter::repeat(0u8).take(512 - rem));
        }
    }

    fn finish_tar(mut out: Vec<u8>) -> Vec<u8> {
        out.extend(std::iter::repeat(0u8).take(1024));
        out
    }

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn git_url_and_ref_validation_blocks_injection() {
        assert!(validate_git_url("https://github.com/Brustl-Labs/Ichor.git").is_ok());
        assert!(validate_git_url("ssh://git@github.com/Brustl-Labs/Ichor.git").is_ok());
        assert!(validate_git_url("git@github.com:Brustl-Labs/Ichor.git").is_ok());

        let root = temp_dir("git_inject");
        let pwn_marker = root.join("pwned_marker");

        let bad_urls = [
            format!("--upload-pack=touch {}", pwn_marker.display()),
            "--upload-pack=sh".to_string(),
            "-uorigin".to_string(),
            format!("ext::sh -c touch\\ {}", pwn_marker.display()),
            "EXT::sh -c id".to_string(),
            "fd::17/foo".to_string(),
            "http://example.com/repo.git".to_string(),
            "git://example.com/repo.git".to_string(),
            "file:///etc/passwd".to_string(),
            "https://example.com/repo\n.git".to_string(),
            "git@host:-badpath".to_string(),
            "".to_string(),
        ];
        for url in &bad_urls {
            let err = fetch_git_dependency(
                "evil",
                url,
                None,
                None,
                None,
                false,
                "ichor.toml",
                Span::dummy(),
            )
            .expect_err(&format!("expected git URL `{}` to fail", url));
            assert_eq!(err.code, "E0504");
        }
        assert!(!pwn_marker.exists(), "command must never have executed");

        let bad_refs = [
            "--force",
            "--upload-pack=id",
            "-b",
            "main\n--flag",
            "main..HEAD",
            "HEAD@{0}",
            "",
        ];
        for r in bad_refs {
            let err = fetch_git_dependency(
                "evil",
                "https://github.com/Brustl-Labs/Ichor.git",
                Some(r),
                None,
                None,
                true,
                "ichor.toml",
                Span::dummy(),
            )
            .expect_err(&format!("expected git ref `{}` to fail", r));
            assert_eq!(err.code, "E0504");
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unpack_tar_rejects_traversal_absolute_links_specials_setuid_and_bombs() {
        let root = temp_dir("tar_sec");
        let escape_target = root.join("escape.txt");

        // 1. Path traversal `../escape.txt` (both .tar and .tar.gz)
        let mut raw = Vec::new();
        append_raw_tar_entry(&mut raw, "../escape.txt", 0o644, b'0', "", b"pwned");
        let tar_bytes = finish_tar(raw);
        for (ext, bytes) in [("tar", tar_bytes.clone()), ("tar.gz", gzip_bytes(&tar_bytes))] {
            let arch = root.join(format!("trav.{}", ext));
            let dest = root.join(format!("extract_trav_{}", ext));
            std::fs::write(&arch, &bytes).unwrap();
            let err = unpack_tar_archive(&arch, &dest, "evil", "ichor.toml", Span::dummy())
                .expect_err("must reject ../escape.txt");
            assert_eq!(err.code, "E0504");
            assert!(!escape_target.exists(), "must not create file outside tmp_dir");
            assert!(!dest.with_extension("tmp_unpack").exists());
        }

        // 2. Absolute path `/etc/passwd`
        let mut raw = Vec::new();
        append_raw_tar_entry(&mut raw, "/etc/passwd", 0o644, b'0', "", b"root:x:0:0");
        let arch = root.join("abs.tar.gz");
        std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
        let err = unpack_tar_archive(&arch, &root.join("ex_abs"), "evil", "ichor.toml", Span::dummy())
            .expect_err("must reject /etc/passwd");
        assert_eq!(err.code, "E0504");

        // 3. Symlink entry
        let mut raw = Vec::new();
        append_raw_tar_entry(&mut raw, "link", 0o777, b'2', "/etc/passwd", b"");
        let arch = root.join("sym.tar.gz");
        std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
        let err = unpack_tar_archive(&arch, &root.join("ex_sym"), "evil", "ichor.toml", Span::dummy())
            .expect_err("must reject symlink");
        assert_eq!(err.code, "E0504");

        // 4. Hardlink entry
        let mut raw = Vec::new();
        append_raw_tar_entry(&mut raw, "hlink", 0o644, b'1', "ichor.toml", b"");
        let arch = root.join("hlink.tar.gz");
        std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
        let err = unpack_tar_archive(&arch, &root.join("ex_hlink"), "evil", "ichor.toml", Span::dummy())
            .expect_err("must reject hardlink");
        assert_eq!(err.code, "E0504");

        // 5. Setuid and setgid bits
        for mode in [0o4755u32, 0o2755u32] {
            let mut raw = Vec::new();
            append_raw_tar_entry(&mut raw, "bin/tool", mode, b'0', "", b"#!/bin/sh");
            let arch = root.join(format!("suid_{:o}.tar.gz", mode));
            std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
            let err = unpack_tar_archive(&arch, &root.join("ex_suid"), "evil", "ichor.toml", Span::dummy())
                .expect_err("must reject setuid/setgid");
            assert_eq!(err.code, "E0504");
        }

        // 6. FIFO and device node
        for (label, tf) in [("fifo", b'6'), ("char", b'3'), ("block", b'4')] {
            let mut raw = Vec::new();
            append_raw_tar_entry(&mut raw, label, 0o644, tf, "", b"");
            let arch = root.join(format!("{}.tar", label));
            std::fs::write(&arch, finish_tar(raw)).unwrap();
            let err = unpack_tar_archive(&arch, &root.join("ex_dev"), "evil", "ichor.toml", Span::dummy())
                .expect_err("must reject special file");
            assert_eq!(err.code, "E0504");
        }

        // 7. Uncompressed size cap (decompression bomb)
        let mut raw = Vec::new();
        let big = vec![b'A'; 4096];
        append_raw_tar_entry(&mut raw, "big.bin", 0o644, b'0', "", &big);
        let arch = root.join("bomb_size.tar.gz");
        std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
        let err = unpack_tar_archive_with_limits(
            &arch,
            &root.join("ex_size"),
            "evil",
            "ichor.toml",
            Span::dummy(),
            1024,
            100,
        )
        .expect_err("must reject archive exceeding byte limit");
        assert_eq!(err.code, "E0504");

        // 8. Entry count cap
        let mut raw = Vec::new();
        for i in 0..10 {
            append_raw_tar_entry(&mut raw, &format!("f{}.txt", i), 0o644, b'0', "", b"ok");
        }
        let arch = root.join("bomb_count.tar.gz");
        std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
        let err = unpack_tar_archive_with_limits(
            &arch,
            &root.join("ex_count"),
            "evil",
            "ichor.toml",
            Span::dummy(),
            1024 * 1024,
            5,
        )
        .expect_err("must reject archive exceeding entry count limit");
        assert_eq!(err.code, "E0504");

        // 9. Valid .tar.gz with nested root flattens cleanly
        let mut raw = Vec::new();
        append_raw_tar_entry(&mut raw, "pkg-1.0.0/", 0o755, b'5', "", b"");
        append_raw_tar_entry(
            &mut raw,
            "pkg-1.0.0/ichor.toml",
            0o644,
            b'0',
            "",
            b"[package]\nname = \"pkg\"\nversion = \"1.0.0\"\n",
        );
        let arch = root.join("good.tar.gz");
        let dest = root.join("ex_good");
        std::fs::write(&arch, gzip_bytes(&finish_tar(raw))).unwrap();
        unpack_tar_archive(&arch, &dest, "pkg", "ichor.toml", Span::dummy())
            .expect("valid archive must unpack");
        assert!(dest.join(MANIFEST_FILENAME).is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn package_name_validation_blocks_traversal() {
        for ok in ["a", "ab", "abc", "http-client", "my_lib", "Pkg123"] {
            assert!(validate_package_name(ok).is_ok(), "expected `{}` valid", ok);
            assert!(try_sparse_index_rel_path(ok).is_ok());
        }
        for bad in ["", "../evil", "a/b", "a\\b", "-evil", "_evil", "pkg..name", "a b"] {
            assert!(validate_package_name(bad).is_err(), "expected `{}` invalid", bad);
            assert!(try_sparse_index_rel_path(bad).is_err());

            let err = fetch_registry_dependency(
                bad,
                "^1.0",
                "https://registry.example.com",
                None,
                None,
                true,
                "ichor.toml",
                Span::dummy(),
            )
            .expect_err("fetch_registry_dependency must reject invalid package name");
            assert_eq!(err.code, "E0504");
        }

        // Also reject malicious pinned_version in fetch_registry_dependency
        let err = fetch_registry_dependency(
            "good-pkg",
            "^1.0",
            "https://registry.example.com",
            Some("1.0.0-../../pwn"),
            None,
            true,
            "ichor.toml",
            Span::dummy(),
        )
        .expect_err("must reject traversal in pinned_version");
        assert_eq!(err.code, "E0504");
    }

    #[test]
    fn resolve_download_url_enforces_scheme_preservation() {
        let base_rec = |dl: Option<&str>| IndexVersionRecord {
            name: "demo".to_string(),
            vers: "1.0.0".to_string(),
            cksum: "0".repeat(64),
            deps: vec![],
            caps: vec![],
            test_caps: vec![],
            dl: dl.map(str::to_string),
            yanked: false,
        };

        // Remote https:// index rejects http:// and file:// in rec.dl and cfg.dl
        let empty_cfg = IndexConfig::default();
        assert!(resolve_download_url(
            "https://reg.example.com",
            &empty_cfg,
            &base_rec(Some("http://evil.example.com/pkg.tar.gz"))
        )
        .is_err());
        assert!(resolve_download_url(
            "https://reg.example.com",
            &empty_cfg,
            &base_rec(Some("file:///etc/passwd"))
        )
        .is_err());
        assert!(resolve_download_url(
            "https://reg.example.com",
            &IndexConfig {
                dl: Some("http://evil.example.com/{crate}/{version}".into()),
                api: None,
            },
            &base_rec(None)
        )
        .is_err());
        assert!(resolve_download_url(
            "https://reg.example.com",
            &IndexConfig {
                dl: Some("file:///tmp/{crate}-{version}.tar.gz".into()),
                api: None,
            },
            &base_rec(None)
        )
        .is_err());

        // Remote https:// index accepts https:// and relative paths
        assert_eq!(
            resolve_download_url(
                "https://reg.example.com",
                &empty_cfg,
                &base_rec(Some("https://cdn.example.com/demo-1.0.0.tar.gz"))
            )
            .unwrap(),
            "https://cdn.example.com/demo-1.0.0.tar.gz"
        );
        assert_eq!(
            resolve_download_url(
                "https://reg.example.com",
                &empty_cfg,
                &base_rec(Some("/dl/demo/1.0.0.tar.gz"))
            )
            .unwrap(),
            "https://reg.example.com/dl/demo/1.0.0.tar.gz"
        );

        // Remote http:// index rejects file://
        assert!(resolve_download_url(
            "http://127.0.0.1:8080",
            &empty_cfg,
            &base_rec(Some("file:///etc/passwd"))
        )
        .is_err());

        // Local file:// index supports file://
        assert_eq!(
            resolve_download_url(
                "file:///tmp/reg",
                &empty_cfg,
                &base_rec(Some("file:///tmp/reg/dl/demo/1.0.0.tar.gz"))
            )
            .unwrap(),
            "file:///tmp/reg/dl/demo/1.0.0.tar.gz"
        );
    }

    #[test]
    fn publish_rejects_remote_http_and_bad_names_and_supports_https() {
        let root = temp_dir("publish_sec");
        let pkg_dir = root.join("demo_pkg");
        std::fs::create_dir_all(pkg_dir.join("src")).unwrap();
        std::fs::write(pkg_dir.join("src/lib.ichor"), "fn ok() -> i64 { return 0; }\n").unwrap();
        let manifest_path = pkg_dir.join(MANIFEST_FILENAME);
        std::fs::write(
            &manifest_path,
            "[package]\nname = \"demo_pkg\"\nversion = \"0.1.0\"\nentry = \"src/lib.ichor\"\n",
        )
        .unwrap();
        let manifest = Manifest::from_path(&manifest_path).unwrap();

        // 1. Rejects non-loopback http:// by default
        let err = publish_to_registry_with_http_policy(
            &manifest,
            Some("http://registry.example.com"),
            false,
            Some(&root.join("out")),
            false,
        )
        .expect_err("must reject non-loopback http:// by default");
        assert_eq!(err.code, "E0504");
        assert!(err.message.contains("plaintext HTTP"));

        // 2. Rejects malicious package name / version in manifest before path joins
        let mut bad_name_manifest = manifest.clone();
        bad_name_manifest.package.as_mut().unwrap().name = "../evil".to_string();
        let err = publish_to_registry(&bad_name_manifest, None, true, Some(&root.join("out")))
            .expect_err("must reject traversal package name");
        assert_eq!(err.code, "E0504");

        let mut bad_ver_manifest = manifest.clone();
        bad_ver_manifest.package.as_mut().unwrap().version = "0.1.0-../../pwn".to_string();
        let err = publish_to_registry(&bad_ver_manifest, None, true, Some(&root.join("out")))
            .expect_err("must reject traversal package version");
        assert_eq!(err.code, "E0504");

        // 3. Supports loopback http://127.0.0.1:<port>
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let req = read_full_http_request(&mut stream);
            let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = stream.write_all(resp);
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            req
        });
        let ok_loopback = publish_to_registry_with_http_policy(
            &manifest,
            Some(&format!("http://127.0.0.1:{}", port)),
            false,
            Some(&root.join("out_loopback")),
            false,
        )
        .expect("loopback http:// publish should succeed");
        assert!(ok_loopback.contains("Published `demo_pkg` v0.1.0"));
        let req_text = handle.join().unwrap();
        assert!(req_text.starts_with("PUT /api/v1/packages/demo_pkg/0.1.0/publish HTTP/1.1"));

        // 4. Supports real https:// endpoint via hardened curl -X PUT (when openssl & python3 are available)
        let cert_path = root.join("cert.pem");
        let key_path = root.join("key.pem");
        let gen = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
                "-days",
                "1",
                "-nodes",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
            ])
            .output();
        if let Ok(g) = gen {
            if g.status.success() {
                let port_file = root.join("https_port.txt");
                let py_script = format!(
                    r#"
import http.server, ssl, sys
class Handler(http.server.BaseHTTPRequestHandler):
    def do_PUT(self):
        length = int(self.headers.get('Content-Length', '0'))
        body = self.rfile.read(length)
        meta = self.headers.get('X-Ichor-Metadata', '')
        if self.path == '/api/v1/packages/demo_pkg/0.1.0/publish' and len(body) > 0 and 'demo_pkg' in meta:
            self.send_response(200)
            self.send_header('Content-Length', '2')
            self.end_headers()
            self.wfile.write(b'ok')
        else:
            self.send_response(400)
            self.end_headers()
    def log_message(self, *args):
        pass
srv = http.server.HTTPServer(('127.0.0.1', 0), Handler)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(certfile={cert:?}, keyfile={key:?})
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
with open({port_file:?}, 'w') as f:
    f.write(str(srv.server_address[1]))
srv.handle_request()
"#,
                    cert = cert_path.to_str().unwrap(),
                    key = key_path.to_str().unwrap(),
                    port_file = port_file.to_str().unwrap(),
                );
                let mut py = Command::new("python3")
                    .arg("-c")
                    .arg(&py_script)
                    .spawn()
                    .expect("spawn python3 https mock server");
                let mut https_port = None;
                for _ in 0..50 {
                    if let Ok(s) = std::fs::read_to_string(&port_file) {
                        if let Ok(p) = s.trim().parse::<u16>() {
                            https_port = Some(p);
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                let https_port = https_port.expect("https server should bind port");
                let _ca_lock = CURL_CA_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let prev_ca = std::env::var_os("CURL_CA_BUNDLE");
                std::env::set_var("CURL_CA_BUNDLE", &cert_path);
                let pub_res = publish_to_registry(
                    &manifest,
                    Some(&format!("https://127.0.0.1:{}", https_port)),
                    false,
                    Some(&root.join("out_https")),
                );
                match prev_ca {
                    Some(v) => std::env::set_var("CURL_CA_BUNDLE", v),
                    None => std::env::remove_var("CURL_CA_BUNDLE"),
                }
                drop(_ca_lock);
                let _ = py.wait();
                let ok_https = pub_res.expect("https:// publish via hardened curl should succeed");
                assert!(ok_https.contains("Published `demo_pkg` v0.1.0"));
            }
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    fn read_full_http_request(stream: &mut TcpStream) -> String {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut header_end: Option<usize> = None;
        let mut content_length: usize = 0;

        loop {
            if let Some(end) = header_end {
                if raw.len() >= end + content_length {
                    break;
                }
            }
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let header_str = String::from_utf8_lossy(&raw[..pos]);
                            for line in header_str.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        if let Ok(len) = v.trim().parse::<usize>() {
                                            content_length = len;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                Err(_) => break,
            }
        }

        let end = header_end.unwrap_or(raw.len());
        String::from_utf8_lossy(&raw[..end]).to_string()
    }

    #[test]
    fn http_helpers_reject_crlf_and_enforce_response_size_cap() {
        // 1. CRLF injection rejected in host, path, and metadata header
        assert!(http_get_bytes("127.0.0.1:80/a\r\nX-Injected: 1", None).is_err());
        assert!(http_get_bytes("127.0.0.1:80/a\nX-Injected: 1", None).is_err());
        assert!(http_get_bytes("127.0.0.1\r\n:80/", None).is_err());
        assert!(http_put_bytes("http://127.0.0.1:80/a\r\n", b"body", "{}", None).is_err());
        assert!(http_put_bytes("http://127.0.0.1:80/a", b"body", "{}\r\nX-Evil: 1", None).is_err());
        assert!(http_put_bytes("http://127.0.0.1:80/a", b"body", "{}\nX-Evil: 1", None).is_err());
        assert!(http_get_bytes("127.0.0.1:80/a", Some("tok\r\nX-Evil: 1")).is_err());

        // 2. Oversized HTTP response aborted by byte cap
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = read_full_http_request(&mut stream);
                    let body = vec![b'X'; 4096];
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&body);
                    let _ = stream.flush();
                }
            }
        });

        let get_err = http_get_bytes_capped(&format!("127.0.0.1:{}/big", port), 512, None)
            .expect_err("http_get_bytes must abort oversized response");
        assert!(get_err.contains("maximum size limit"));

        let put_err = http_put_bytes_capped(
            &format!("http://127.0.0.1:{}/big", port),
            b"payload",
            "{\"name\":\"x\"}",
            512,
            None,
        )
        .expect_err("http_put_bytes must abort oversized response");
        assert!(put_err.contains("maximum size limit"));

        let _ = server.join();
    }

    #[test]
    fn bearer_token_not_sent_over_plaintext_http_by_default_and_redacted_in_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut reqs = Vec::new();
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_full_http_request(&mut stream);
                reqs.push(req);
                let resp = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp);
                let _ = stream.flush();
            }
            reqs
        });

        let url = format!("http://127.0.0.1:{}/index", port);
        // 1. Default policy (allow_insecure_http = false) must NOT send Authorization header over http://
        fetch_url_bytes_with_auth(&url, Some("secret_tok_123"), false).unwrap();
        // 2. Explicit allow_insecure_http = true sends Bearer header
        fetch_url_bytes_with_auth(&url, Some("secret_tok_123"), true).unwrap();

        let reqs = server.join().unwrap();
        assert!(!reqs[0].contains("Authorization:"), "must not leak token over plaintext HTTP by default: {}", reqs[0]);
        assert!(reqs[1].contains("Authorization: Bearer secret_tok_123"), "expected Bearer header when insecure HTTP explicitly allowed: {}", reqs[1]);

        // 3. Token redaction
        assert_eq!(
            redact_token("curl failed with secret_tok_123 in output", Some("secret_tok_123")),
            "curl failed with [REDACTED] in output"
        );
    }

    #[test]
    fn backtracking_semver_solver_unifies_overlapping_and_transitive_constraints() {
        let mk = |name: &str, vers: &str, deps: Vec<(&str, &str)>| IndexVersionRecord {
            name: name.to_string(),
            vers: vers.to_string(),
            cksum: "0".repeat(64),
            deps: deps
                .into_iter()
                .map(|(n, r)| IndexDep {
                    name: n.to_string(),
                    req: r.to_string(),
                    registry: None,
                })
                .collect(),
            caps: vec![],
            test_caps: vec![],
            dl: None,
            yanked: false,
        };

        // Scenario:
        // root depends on `a ^1.0` and `b ^1.0`
        // `a 1.1.0` depends on `c ^2.0` (incompatible with `b`!)
        // `a 1.0.0` depends on `c ^1.0`
        // `b 1.0.0` depends on `c >=1.2, <1.4`
        // `c` has `1.1.0`, `1.3.0`, `1.5.0`, `2.0.0`
        // Solver must backtrack `a` from 1.1.0 -> 1.0.0 and unify `c` to 1.3.0!
        let mut reg: BTreeMap<&str, Vec<IndexVersionRecord>> = BTreeMap::new();
        reg.insert(
            "a",
            vec![
                mk("a", "1.0.0", vec![("c", "^1.0")]),
                mk("a", "1.1.0", vec![("c", "^2.0")]),
            ],
        );
        reg.insert("b", vec![mk("b", "1.0.0", vec![("c", ">=1.2, <1.4")])]);
        reg.insert(
            "c",
            vec![
                mk("c", "1.1.0", vec![]),
                mk("c", "1.3.0", vec![]),
                mk("c", "1.5.0", vec![]),
                mk("c", "2.0.0", vec![]),
            ],
        );

        let roots = vec![
            RegistryConstraint {
                name: "a".into(),
                registry_url: "https://reg.test".into(),
                req: VersionReq::parse("^1.0").unwrap(),
                req_str: "^1.0".into(),
                requested_by: "root".into(),
            },
            RegistryConstraint {
                name: "b".into(),
                registry_url: "https://reg.test".into(),
                req: VersionReq::parse("^1.0").unwrap(),
                req_str: "^1.0".into(),
                requested_by: "root".into(),
            },
        ];

        let solved = resolve_registry_versions(&roots, &BTreeMap::new(), &mut |name, _url| {
            reg.get(name)
                .cloned()
                .ok_or_else(|| format!("unknown pkg {}", name))
        })
        .expect("backtracking solver must find unified solution");

        assert_eq!(solved[&("a".into(), "https://reg.test".into())].vers, "1.0.0");
        assert_eq!(solved[&("b".into(), "https://reg.test".into())].vers, "1.0.0");
        assert_eq!(solved[&("c".into(), "https://reg.test".into())].vers, "1.3.0");
    }

    static CURL_CA_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn curl_auth_config_validates_and_escapes_header_values() {
        assert_eq!(
            format_curl_auth_config("tok_abc123").unwrap(),
            "header = \"Authorization: Bearer tok_abc123\"\n"
        );
        assert_eq!(
            format_curl_auth_config("  tok_trimmed  ").unwrap(),
            "header = \"Authorization: Bearer tok_trimmed\"\n"
        );
        assert_eq!(
            format_curl_auth_config("tok\"quote\\slash").unwrap(),
            "header = \"Authorization: Bearer tok\\\"quote\\\\slash\"\n"
        );

        for bad in [
            "",
            "   ",
            "tok with space",
            "tok\r\nX-Evil: 1",
            "tok\nurl = https://evil.example",
            "tok\x00null",
            "tok\x1besc",
            "tok\ttab",
        ] {
            assert!(
                format_curl_auth_config(bad).is_err(),
                "expected invalid token {:?} to be rejected",
                bad
            );
        }

        assert!(escape_curl_config_value("ok\"\\val").is_ok());
        assert!(escape_curl_config_value("bad\nline").is_err());
        assert!(escape_curl_config_value("bad\rline").is_err());
        assert!(escape_curl_config_value("bad\x07bell").is_err());
    }

    #[test]
    fn temp_body_file_sets_0600_and_cleans_up_on_drop_and_panic() {
        let payload = b"archive\x00binary\xffpayload";
        let path_normal = {
            let tmp = TempBodyFile::create(payload).expect("create temp body file");
            let p = tmp.path().to_path_buf();
            assert!(p.is_file());
            assert_eq!(std::fs::read(&p).unwrap(), payload);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o600, "temp body file must have 0600 permissions");
            }
            p
        };
        assert!(
            !path_normal.exists(),
            "temp body file must be removed on normal drop"
        );

        let leaked_path = std::sync::Arc::new(std::sync::Mutex::new(None::<PathBuf>));
        let leaked_clone = std::sync::Arc::clone(&leaked_path);
        let res = std::panic::catch_unwind(move || {
            let tmp = TempBodyFile::create(b"panic-body").expect("create temp body file");
            *leaked_clone.lock().unwrap() = Some(tmp.path().to_path_buf());
            panic!("simulated panic while temp body file is alive");
        });
        assert!(res.is_err());
        let p = leaked_path.lock().unwrap().clone().expect("path recorded");
        assert!(
            !p.exists(),
            "temp body file must be removed even on panic unwind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn curl_https_get_and_put_never_pass_auth_token_in_argv_and_cleanup_temp_body() {
        use std::os::unix::fs::PermissionsExt;

        let root = temp_dir("curl_argv_audit");
        let argv_file = root.join("argv.txt");
        let stdin_file = root.join("stdin.txt");
        let body_copy = root.join("body.bin");
        let body_meta = root.join("body_meta.txt");
        let fake_curl = root.join("fake_curl.py");

        let script = format!(
            r#"#!/usr/bin/env python3
import os, sys

argv_path = {argv:?}
stdin_path = {stdin:?}
body_copy_path = {body_copy:?}
body_meta_path = {body_meta:?}

args = sys.argv[1:]
with open(argv_path, "w") as f:
    for a in args:
        f.write(a + "\n")

stdin_data = sys.stdin.read()
with open(stdin_path, "w") as f:
    f.write(stdin_data)

for i, a in enumerate(args):
    if a == "--data-binary" and i + 1 < len(args) and args[i + 1].startswith("@"):
        bp = args[i + 1][1:]
        mode = os.stat(bp).st_mode & 0o777
        with open(body_meta_path, "w") as f:
            f.write(f"{{bp}}\n{{mode:04o}}\n")
        with open(bp, "rb") as src, open(body_copy_path, "wb") as dst:
            dst.write(src.read())

if any("fail-now" in a for a in args):
    sys.stderr.write("simulated failure leaking " + stdin_data)
    sys.exit(22)

sys.stdout.buffer.write(b"ok-response")
"#,
            argv = argv_file.to_str().unwrap(),
            stdin = stdin_file.to_str().unwrap(),
            body_copy = body_copy.to_str().unwrap(),
            body_meta = body_meta.to_str().unwrap(),
        );
        std::fs::write(&fake_curl, script).unwrap();
        std::fs::set_permissions(&fake_curl, std::fs::Permissions::from_mode(0o755)).unwrap();

        // 1. HTTPS GET with Bearer token containing quotes and backslash
        let get_token = "secret_get_tok_\"q\"\\b";
        let get_out = fetch_url_bytes_with_auth_via_curl(
            "https://registry.example.com/index/a",
            Some(get_token),
            false,
            fake_curl.as_os_str(),
        )
        .expect("fake curl GET should succeed");
        assert_eq!(get_out, b"ok-response");

        let get_argv = std::fs::read_to_string(&argv_file).unwrap();
        let get_stdin = std::fs::read_to_string(&stdin_file).unwrap();
        assert!(
            !get_argv.contains("Authorization") && !get_argv.contains("secret_get_tok"),
            "GET argv must never contain Authorization or raw token:\n{}",
            get_argv
        );
        assert!(get_argv.contains("-K\n-\n"), "GET must pass `-K -`:\n{}", get_argv);
        assert_eq!(
            get_stdin,
            "header = \"Authorization: Bearer secret_get_tok_\\\"q\\\"\\\\b\"\n"
        );

        // 2. HTTPS PUT with Bearer token + binary payload
        let put_token = "secret_put_tok_98765";
        let payload = b"gzip\x00body\xffbytes";
        let put_out = https_put_bytes_via_curl(
            "https://registry.example.com/api/v1/packages/demo/0.1.0/publish",
            payload,
            "{\"name\":\"demo\"}",
            Some(put_token),
            fake_curl.as_os_str(),
        )
        .expect("fake curl PUT should succeed");
        assert_eq!(put_out, b"ok-response");

        let put_argv = std::fs::read_to_string(&argv_file).unwrap();
        let put_stdin = std::fs::read_to_string(&stdin_file).unwrap();
        let meta = std::fs::read_to_string(&body_meta).unwrap();
        let mut meta_lines = meta.lines();
        let temp_body_path = PathBuf::from(meta_lines.next().unwrap());
        let temp_body_mode = meta_lines.next().unwrap();

        assert!(
            !put_argv.contains("Authorization") && !put_argv.contains(put_token),
            "PUT argv must never contain Authorization or raw token:\n{}",
            put_argv
        );
        assert!(put_argv.contains("-K\n-\n"), "PUT must pass `-K -`:\n{}", put_argv);
        assert!(
            put_argv.contains(&format!("--data-binary\n@{}\n", temp_body_path.display())),
            "PUT must pass `--data-binary @<temp_path>`:\n{}",
            put_argv
        );
        assert_eq!(
            put_stdin,
            format!("header = \"Authorization: Bearer {}\"\n", put_token)
        );
        assert_eq!(temp_body_mode, "0600", "temp body file must have mode 0600");
        assert_eq!(std::fs::read(&body_copy).unwrap(), payload);
        assert!(
            !String::from_utf8_lossy(&std::fs::read(&body_copy).unwrap()).contains(put_token),
            "temp body file must never contain auth token"
        );
        assert!(
            !temp_body_path.exists(),
            "temp body file must be deleted after PUT returns"
        );

        // 3. HTTPS PUT failure path still redacts token and deletes temp body file
        let err = https_put_bytes_via_curl(
            "https://registry.example.com/fail-now",
            b"err-body",
            "{\"name\":\"demo\"}",
            Some(put_token),
            fake_curl.as_os_str(),
        )
        .expect_err("fake curl PUT failure should return Err");
        assert!(!err.contains(put_token), "error must redact token: {}", err);
        assert!(err.contains("[REDACTED]"), "error must contain [REDACTED]: {}", err);
        let err_meta = std::fs::read_to_string(&body_meta).unwrap();
        let err_temp_path = PathBuf::from(err_meta.lines().next().unwrap());
        assert!(
            !err_temp_path.exists(),
            "temp body file must be deleted even when curl fails"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn https_get_and_put_deliver_bearer_token_over_real_curl_k_stdin() {
        let root = temp_dir("real_curl_k_auth");
        let cert_path = root.join("cert.pem");
        let key_path = root.join("key.pem");
        let gen = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
                "-days",
                "1",
                "-nodes",
                "-subj",
                "/CN=127.0.0.1",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
            ])
            .output();
        if let Ok(g) = gen {
            if g.status.success() {
                let port_file = root.join("port.txt");
                let token = "real_curl_bearer_tok_42";
                let py_script = format!(
                    r#"
import http.server, ssl
EXPECTED = "Bearer {tok}"
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.headers.get('Authorization') == EXPECTED:
            self.send_response(200)
            self.send_header('Content-Length', '6')
            self.end_headers()
            self.wfile.write(b'get-ok')
        else:
            self.send_response(401)
            self.end_headers()
    def do_PUT(self):
        length = int(self.headers.get('Content-Length', '0'))
        body = self.rfile.read(length)
        if self.headers.get('Authorization') == EXPECTED and body == b'put-payload':
            self.send_response(200)
            self.send_header('Content-Length', '6')
            self.end_headers()
            self.wfile.write(b'put-ok')
        else:
            self.send_response(401)
            self.end_headers()
    def log_message(self, *args):
        pass
srv = http.server.HTTPServer(('127.0.0.1', 0), Handler)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
ctx.load_cert_chain(certfile={cert:?}, keyfile={key:?})
srv.socket = ctx.wrap_socket(srv.socket, server_side=True)
with open({port_file:?}, 'w') as f:
    f.write(str(srv.server_address[1]))
srv.handle_request()
srv.handle_request()
"#,
                    tok = token,
                    cert = cert_path.to_str().unwrap(),
                    key = key_path.to_str().unwrap(),
                    port_file = port_file.to_str().unwrap(),
                );
                let mut py = Command::new("python3")
                    .arg("-c")
                    .arg(&py_script)
                    .spawn()
                    .expect("spawn python3 https mock server");
                let mut https_port = None;
                for _ in 0..50 {
                    if let Ok(s) = std::fs::read_to_string(&port_file) {
                        if let Ok(p) = s.trim().parse::<u16>() {
                            https_port = Some(p);
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                let https_port = https_port.expect("https server should bind port");
                let _ca_lock = CURL_CA_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let prev_ca = std::env::var_os("CURL_CA_BUNDLE");
                std::env::set_var("CURL_CA_BUNDLE", &cert_path);
                let get_res = fetch_url_bytes_with_auth(
                    &format!("https://127.0.0.1:{}/index", https_port),
                    Some(token),
                    false,
                );
                let put_res = https_put_bytes(
                    &format!("https://127.0.0.1:{}/publish", https_port),
                    b"put-payload",
                    "{\"name\":\"demo\"}",
                    Some(token),
                );
                match prev_ca {
                    Some(v) => std::env::set_var("CURL_CA_BUNDLE", v),
                    None => std::env::remove_var("CURL_CA_BUNDLE"),
                }
                drop(_ca_lock);
                let _ = py.wait();
                assert_eq!(get_res.expect("HTTPS GET with -K - auth must succeed"), b"get-ok");
                assert_eq!(put_res.expect("HTTPS PUT with -K - auth must succeed"), b"put-ok");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn publish_rejects_path_and_git_dependencies_in_normal_and_dry_run_modes() {
        let root = temp_dir("publish_non_reg_deps");
        let pkg_dir = root.join("app_pkg");
        std::fs::create_dir_all(pkg_dir.join("src")).unwrap();
        std::fs::write(pkg_dir.join("src/lib.ichor"), "fn ok() -> i64 { return 0; }\n").unwrap();
        let manifest_path = pkg_dir.join(MANIFEST_FILENAME);
        std::fs::write(
            &manifest_path,
            r#"
[package]
name = "app_pkg"
version = "0.2.0"
entry = "src/lib.ichor"

[dependencies]
reg_dep = "^1.0"
local_dep = { path = "../local_dep" }
git_dep = { git = "https://github.com/example/git_dep.git", tag = "v1.0.0" }
"#,
        )
        .unwrap();
        let manifest = Manifest::from_path(&manifest_path).unwrap();

        let out_dry = root.join("out_dry");
        let err_dry = publish_to_registry_with_http_policy(&manifest, None, true, Some(&out_dry), false)
            .expect_err("dry-run publish must reject Path and Git dependencies");
        assert_eq!(err_dry.code, "E0504");
        assert!(
            err_dry.message.contains("local_dep") && err_dry.message.contains("git_dep"),
            "error must list offending non-registry dependencies: {}",
            err_dry.message
        );
        assert!(
            !err_dry.message.contains("reg_dep"),
            "error must not blame valid registry dependency: {}",
            err_dry.message
        );
        assert!(
            !out_dry.join("app_pkg-0.2.0.tar.gz").exists(),
            "archive must not be created when publish validation fails"
        );

        let local_reg = root.join("local_reg");
        std::fs::create_dir_all(&local_reg).unwrap();
        let reg_url = format!("file://{}", local_reg.display());
        let out_normal = root.join("out_normal");
        let err_normal = publish_to_registry_with_http_policy(
            &manifest,
            Some(&reg_url),
            false,
            Some(&out_normal),
            false,
        )
        .expect_err("normal publish must reject Path and Git dependencies");
        assert_eq!(err_normal.code, "E0504");
        assert!(
            err_normal.message.contains("local_dep") && err_normal.message.contains("git_dep"),
            "error must list offending non-registry dependencies: {}",
            err_normal.message
        );
        assert!(
            !out_normal.join("app_pkg-0.2.0.tar.gz").exists(),
            "archive must not be created when publish validation fails"
        );

        // Verify a manifest with ONLY registry dependencies passes dry-run
        std::fs::write(
            &manifest_path,
            r#"
[package]
name = "app_pkg"
version = "0.2.0"
entry = "src/lib.ichor"

[dependencies]
reg_dep = "^1.0"
"#,
        )
        .unwrap();
        let clean_manifest = Manifest::from_path(&manifest_path).unwrap();
        let out_ok = root.join("out_ok");
        let ok = publish_to_registry_with_http_policy(&clean_manifest, None, true, Some(&out_ok), false)
            .expect("publish with only registry dependencies must succeed in dry-run");
        assert!(ok.contains("Dry run: packaged `app_pkg` v0.2.0"));
        assert!(out_ok.join("app_pkg-0.2.0.tar.gz").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }
}
