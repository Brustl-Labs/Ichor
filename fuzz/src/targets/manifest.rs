//! In-process fuzz target for `ichor-manifest` TOML, manifest, lockfile, and semver parsing.

use std::path::Path;

use ichor_manifest::toml_parser::parse_toml;
use ichor_manifest::{parse_pkg_spec, HostCapability, Lockfile, Manifest, Version, VersionReq};

use crate::FuzzTarget;

pub struct ManifestTarget;

impl FuzzTarget for ManifestTarget {
    const NAME: &'static str = "fuzz_manifest";

    fn run(data: &[u8]) {
        let src = String::from_utf8_lossy(data);
        let _ = parse_toml(&src, "ichor.toml");
        let _ = Manifest::parse(&src, Path::new("ichor.toml"));
        let _ = Lockfile::parse(&src, Path::new("ichor.lock"));

        // Exercise semver, package spec, and capability parsers on bounded slices/lines.
        for line in src.lines().take(16) {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.len() > 256 {
                continue;
            }
            let _ = parse_pkg_spec(trimmed);
            let _ = Version::parse(trimmed);
            let _ = VersionReq::parse(trimmed);
            let _ = HostCapability::parse(trimmed);
        }
    }
}
