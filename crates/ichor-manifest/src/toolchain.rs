use std::path::{Path, PathBuf};

use ichor_span::{Diagnostic, Span};

use crate::registry::ichor_home;
use crate::semver::Version;
use crate::{Manifest, MANIFEST_FILENAME};

/// Current compiler version (overridable via `ICHOR_TOOLCHAIN_VERSION` for testing/CI).
pub fn active_toolchain_version() -> String {
    if let Ok(v) = std::env::var("ICHOR_TOOLCHAIN_VERSION") {
        let trimmed = v.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    env!("CARGO_PKG_VERSION").to_string()
}

/// Directory storing installed toolchains under `$ICHOR_HOME/toolchains`.
pub fn toolchains_dir() -> PathBuf {
    ichor_home().join("toolchains")
}

fn tc_err(file: &str, msg: impl Into<String>, note: impl Into<String>, span: Span) -> Diagnostic {
    Diagnostic::error("E0504", msg, span)
        .with_file(file)
        .with_note(note, None)
}

fn validate_toolchain_version<'a>(
    version: &'a str,
    file: &str,
    span: Span,
) -> Result<&'a str, Diagnostic> {
    if version.chars().any(|c| c.is_control()) {
        return Err(tc_err(
            file,
            format!("invalid toolchain version `{}`: control characters are not allowed", version),
            "pass a valid SemVer version such as `0.1.0`",
            span,
        ));
    }
    let v = version.trim();
    if v.is_empty() {
        return Err(tc_err(
            file,
            "missing toolchain version",
            "pass a version such as `0.1.0`",
            span,
        ));
    }
    if v.contains('/') || v.contains('\\') || v.contains("..") {
        return Err(tc_err(
            file,
            format!(
                "invalid toolchain version `{}`: path separators and `..` are not allowed",
                v
            ),
            "pass a valid SemVer version such as `0.1.0`",
            span,
        ));
    }
    Version::parse(v).map_err(|e| {
        tc_err(
            file,
            format!("invalid toolchain version `{}`: {}", v, e),
            "pass a valid SemVer version such as `0.1.0`",
            span,
        )
    })?;
    Ok(v)
}

/// Pins `[toolchain] version = "<version>"` (and optional `channel`) in `ichor.toml`.
pub fn toolchain_pin(
    manifest_path: &Path,
    version: &str,
    channel: Option<&str>,
) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    let v = validate_toolchain_version(version, &file_str, Span::dummy())?;
    if let Some(ch) = channel {
        if ch.chars().any(|c| c.is_control() || c == '"' || c == '\\') {
            return Err(tc_err(
                &file_str,
                format!("invalid toolchain channel `{}`", ch),
                "use a channel name such as `stable`, `beta`, or `nightly`",
                Span::dummy(),
            ));
        }
    }
    // Validate existing manifest parses cleanly first.
    let _ = Manifest::from_path(manifest_path)?;
    let existing = std::fs::read_to_string(manifest_path).map_err(|e| {
        tc_err(
            &file_str,
            format!("failed to read `{}`: {}", manifest_path.display(), e),
            "run `ichor pkg init` first or pass `--manifest-path <path/to/ichor.toml>`",
            Span::dummy(),
        )
    })?;

    let mut new_section = format!("[toolchain]\nversion = \"{}\"\n", v);
    if let Some(ch) = channel {
        new_section.push_str(&format!("channel = \"{}\"\n", ch));
    }

    let updated = replace_or_append_section(&existing, "toolchain", &new_section);
    std::fs::write(manifest_path, &updated).map_err(|e| {
        tc_err(
            &file_str,
            format!("failed to write `{}`: {}", manifest_path.display(), e),
            "check write permissions on `ichor.toml`",
            Span::dummy(),
        )
    })?;

    Ok(format!(
        "Pinned toolchain version `{}` in `{}`\n",
        v,
        manifest_path.display()
    ))
}

/// Installs/registers a toolchain version in `$ICHOR_HOME/toolchains/<version>`.
pub fn toolchain_install(version: &str, offline: bool) -> Result<String, Diagnostic> {
    let v = validate_toolchain_version(version, "toolchain", Span::dummy())?;

    let tc_dir = toolchains_dir().join(v);
    let marker = tc_dir.join("toolchain.toml");
    if marker.is_file() {
        return Ok(format!(
            "Toolchain `ichor {}` is already installed at `{}`\n",
            v,
            tc_dir.display()
        ));
    }

    let active = active_toolchain_version();
    if offline && v != active {
        return Err(tc_err(
            "toolchain",
            format!(
                "offline mode: toolchain `ichor {}` is not installed in `{}`",
                v,
                toolchains_dir().display()
            ),
            format!(
                "run `ichor toolchain install {}` while online, or pin the active version with `ichor toolchain pin {}`",
                v, active
            ),
            Span::dummy(),
        ));
    }

    std::fs::create_dir_all(&tc_dir).map_err(|e| {
        tc_err(
            "toolchain",
            format!(
                "failed to create toolchain directory `{}`: {}",
                tc_dir.display(),
                e
            ),
            "check permissions or set `ICHOR_HOME` to a writable directory",
            Span::dummy(),
        )
    })?;

    let meta = format!(
        "version = \"{}\"\ninstalled_by = \"ichor {}\"\n",
        v, active
    );
    std::fs::write(&marker, meta).map_err(|e| {
        tc_err(
            "toolchain",
            format!("failed to write toolchain metadata `{}`: {}", marker.display(), e),
            "check filesystem permissions",
            Span::dummy(),
        )
    })?;

    Ok(format!(
        "Installed toolchain `ichor {}` at `{}`\n",
        v,
        tc_dir.display()
    ))
}

/// Verifies that the active compiler version (or installed toolchain) matches `[toolchain].version`
/// in `ichor.toml`.
pub fn toolchain_verify(manifest_path: &Path) -> Result<String, Diagnostic> {
    let file_str = manifest_path.display().to_string();
    let manifest = Manifest::from_path(manifest_path)?;
    let active = active_toolchain_version();

    let Some(tc) = &manifest.toolchain else {
        return Err(tc_err(
            &file_str,
            format!(
                "no `[toolchain]` section declared in `{}`",
                manifest_path.display()
            ),
            format!(
                "run `ichor toolchain pin {}` to pin the compiler version in `{}`",
                active, MANIFEST_FILENAME
            ),
            Span::dummy(),
        ));
    };

    let pinned_ver = validate_toolchain_version(&tc.version, &file_str, tc.version_span)?;

    if pinned_ver == active {
        return Ok(format!(
            "Toolchain OK: active `ichor {}` matches pinned `[toolchain].version = \"{}\"` in `{}`\n",
            active,
            pinned_ver,
            manifest_path.display()
        ));
    }

    let installed_marker = toolchains_dir().join(pinned_ver).join("toolchain.toml");
    if installed_marker.is_file() {
        return Err(tc_err(
            &file_str,
            format!(
                "toolchain mismatch: `{}` pins `[toolchain].version = \"{}\"`, but active compiler is `ichor {}`",
                manifest_path.display(),
                tc.version,
                active
            ),
            format!(
                "toolchain `{}` is installed at `{}`; switch to it or update the pin with `ichor toolchain pin {}`",
                tc.version,
                toolchains_dir().join(&tc.version).display(),
                active
            ),
            tc.version_span,
        ));
    }

    Err(tc_err(
        &file_str,
        format!(
            "toolchain mismatch: `{}` pins `[toolchain].version = \"{}\"`, but active compiler is `ichor {}`",
            manifest_path.display(),
            tc.version,
            active
        ),
        format!(
            "run `ichor toolchain install {}` to install the pinned version, or run `ichor toolchain pin {}` to update `ichor.toml`",
            tc.version, active
        ),
        tc.version_span,
    ))
}

/// Displays active and pinned toolchain information.
pub fn toolchain_show(manifest_path: Option<&Path>) -> Result<String, Diagnostic> {
    let active = active_toolchain_version();
    let mut out = format!("Active toolchain: ichor {}\n", active);
    if let Some(mp) = manifest_path {
        if mp.is_file() {
            let m = Manifest::from_path(mp)?;
            if let Some(tc) = &m.toolchain {
                out.push_str(&format!(
                    "Pinned toolchain ({}): version = \"{}\"",
                    mp.display(),
                    tc.version
                ));
                if let Some(ch) = &tc.channel {
                    out.push_str(&format!(", channel = \"{}\"", ch));
                }
                out.push('\n');
            } else {
                out.push_str(&format!(
                    "Pinned toolchain ({}): none (run `ichor toolchain pin {}`)\n",
                    mp.display(),
                    active
                ));
            }
        }
    }
    Ok(out)
}

/// Replaces an existing `[section]` block in TOML text or appends it at the end.
pub fn replace_or_append_section(source: &str, section_name: &str, replacement: &str) -> String {
    let target_header = format!("[{}]", section_name);
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let mut replaced = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == target_header {
            replaced = true;
            for rline in replacement.trim_end().lines() {
                out.push(rline.to_string());
            }
            i += 1;
            while i < lines.len() {
                let next_trim = lines[i].trim();
                if next_trim.starts_with('[') && !next_trim.starts_with("[[") {
                    break;
                }
                if next_trim.starts_with("[[") {
                    break;
                }
                i += 1;
            }
            if i < lines.len() {
                out.push(String::new());
            }
            continue;
        }
        out.push(lines[i].to_string());
        i += 1;
    }

    if !replaced {
        if !out.is_empty() && !out.last().unwrap().trim().is_empty() {
            out.push(String::new());
        }
        for rline in replacement.trim_end().lines() {
            out.push(rline.to_string());
        }
    }

    let mut result = out.join("\n");
    if !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolchain_install_and_pin_reject_malicious_versions() {
        let root = std::env::temp_dir().join(format!(
            "ichor_tc_sec_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let manifest_path = root.join(MANIFEST_FILENAME);
        std::fs::write(
            &manifest_path,
            "[package]\nname = \"tc_test\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();

        let malicious = [
            "../../evil",
            "../escape",
            "1.0.0/../../pwn",
            "1.0.0\\..\\pwn",
            "1.0.0-../../pwn",
            "1.0.0+../../pwn",
            "1.0.0\n[dependencies]",
            "1.0.0\r\n",
            "/etc/passwd",
            "",
        ];
        for bad in malicious {
            let inst_err = toolchain_install(bad, false)
                .expect_err(&format!("toolchain_install should reject `{}`", bad));
            assert_eq!(inst_err.code, "E0504");

            let pin_err = toolchain_pin(&manifest_path, bad, None)
                .expect_err(&format!("toolchain_pin should reject `{}`", bad));
            assert_eq!(pin_err.code, "E0504");
        }

        // Valid version succeeds in toolchain_pin
        let ok = toolchain_pin(&manifest_path, "1.2.3-rc.1", Some("stable"))
            .expect("valid semver should pin cleanly");
        assert!(ok.contains("1.2.3-rc.1"));

        let _ = std::fs::remove_dir_all(&root);
    }
}
